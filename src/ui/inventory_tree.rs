//! The Input inventory as a folder tree.
//!
//! Built once per scan from `Inventory::entries`, `kinds` and `sizes` (walk order: each
//! folder before its contents), so a frame only draws the rows in view. The top level holds
//! the first-level folders, then the archives and other files of Input itself. A folder row
//! shows what lies below it (images, videos, archive and other files, bytes) and opens on a
//! click; folders start closed, and a new scan starts a new tree.
//!
//! An archive set's row (its first volume, from `Inventory::archives`) opens like a folder:
//! the first time it asks the engine to list it (`Command::ListArchives`), shows the attempt
//! while 7-Zip lists it, then its contents as a subtree in the same row style, built once
//! when the listing arrives (`Tree::listed`). Later volumes, compressed tars and sets without
//! their first volume do not open; their row says why.
use super::{
    AMBER, BLUE, LIST_ROW, MOUSE_SCROLL, MUTED, RichText, VIOLET, Vec2, egui, i18n, kind_icon,
    list_row, spinner, tag,
};
use batch_mover::{
    archive::{self, Failure},
    contents::ArchiveContents,
    input::{EntryKind, Inventory},
    model::ArchiveFailure,
    settings::Language,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

/// Indent per folder level.
const INDENT: f32 = 18.0;

/// What a folder holds, all levels below it; a file counts itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Counts {
    pub images: usize,
    pub videos: usize,
    pub archives: usize,
    pub others: usize,
    pub bytes: u64,
}

impl Counts {
    fn of_file(kind: EntryKind, bytes: u64) -> Self {
        let mut counts = Self {
            bytes,
            ..Self::default()
        };
        match kind {
            EntryKind::Folder => counts.bytes = 0,
            EntryKind::Image => counts.images = 1,
            EntryKind::Video => counts.videos = 1,
            EntryKind::Archive => counts.archives = 1,
            EntryKind::Other => counts.others = 1,
        }
        counts
    }
    fn add(&mut self, other: Self) {
        self.images += other.images;
        self.videos += other.videos;
        self.archives += other.archives;
        self.others += other.others;
        self.bytes += other.bytes;
    }
}

/// What the listed archives hold (`ArchiveContents`), summed for the row and the header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Summary {
    pub images: usize,
    pub videos: usize,
    /// Unpacked bytes of the images and videos.
    pub bytes: u64,
    /// Unpacked bytes of all files.
    pub unpacked: u64,
}

impl Summary {
    fn of(contents: &ArchiveContents) -> Self {
        Self {
            images: contents.images,
            videos: contents.videos,
            bytes: contents.bytes,
            unpacked: contents.unpacked,
        }
    }
    fn add(&mut self, other: Self) {
        self.images += other.images;
        self.videos += other.videos;
        self.bytes += other.bytes;
        self.unpacked += other.unpacked;
    }
}

/// How far an archive set's listing is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Listing {
    /// Not asked for yet, or stopped.
    Unlisted,
    /// Asked for; another archive is listed first.
    Waiting,
    /// 7-Zip lists it: the attempt (1 for the first, without a password) of all.
    Running {
        attempt: usize,
        total: usize,
    },
    Listed(Summary),
    Failed(ArchiveFailure, String),
}

/// What an ARC row is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Role {
    /// The first volume of a set, or a single-file archive: it can be listed.
    Set { path: PathBuf, listing: Listing },
    /// A compressed tar: 7-Zip would only list the tar inside it.
    InnerTar,
    /// A later volume of a set, listed with its first volume.
    Volume { first: String },
    /// A set whose first volume is missing: the file name it should have.
    MissingFirst { first: String },
}

/// What a click in the tree asks the app to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Action {
    /// List this archive (`Command::ListArchives`).
    List(PathBuf),
    /// Open the password vault settings.
    ManagePasswords,
    /// Open the tool setup.
    SetUpTools,
}

/// How the archives of the last **List all archives** came along.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ListAll {
    /// Listed or failed, of `total`.
    pub done: usize,
    pub total: usize,
    /// Some are waiting or being listed.
    pub running: bool,
    pub need_password: usize,
    /// Failed for another reason.
    pub failed: usize,
}

#[derive(Debug)]
pub(super) struct Node {
    name: String,
    /// Relative to Input (inside an archive: the archive's path, then the entry's), for the
    /// tooltip.
    path: String,
    kind: EntryKind,
    depth: usize,
    parent: Option<usize>,
    /// Folders first, then files, each by name without case.
    children: Vec<usize>,
    counts: Counts,
    /// An entry of an archive whose data is encrypted.
    encrypted: bool,
}

#[derive(Debug, Default)]
pub(super) struct Tree {
    nodes: Vec<Node>,
    roots: Vec<usize>,
    expanded: HashSet<usize>,
    /// The rows shown, in order: the top level and the contents of open folders and archives.
    visible: Vec<usize>,
    /// The ARC rows by node.
    roles: HashMap<usize, Role>,
    /// The rows of the archive sets by the path the engine lists them by.
    sets: HashMap<PathBuf, usize>,
    /// The archives of the last List all.
    list_all: Vec<PathBuf>,
}

/// Folders before files, each by name without case.
fn order(nodes: &[Node], list: &mut [usize]) {
    list.sort_by_cached_key(|&n| {
        (
            nodes[n].kind != EntryKind::Folder,
            nodes[n].name.to_lowercase(),
        )
    });
}

impl Tree {
    pub(super) fn new(inventory: &Inventory) -> Self {
        let mut nodes: Vec<Node> = Vec::with_capacity(inventory.entries.len());
        let mut roots = Vec::new();
        // The folders that contain the next entry: (depth, node).
        let mut open: Vec<(usize, usize)> = Vec::new();
        let mut by_path: HashMap<&Path, usize> = HashMap::new();
        for (i, path) in inventory.entries.iter().enumerate() {
            let kind = inventory.kinds.get(i).copied().unwrap_or(EntryKind::Other);
            let bytes = inventory.sizes.get(i).copied().unwrap_or(0);
            let depth = path.components().count().max(1);
            while open.last().is_some_and(|&(d, _)| d >= depth) {
                open.pop();
            }
            let parent = open.last().map(|&(_, node)| node);
            let index = nodes.len();
            nodes.push(Node {
                name: path.file_name().map_or_else(
                    || path.to_string_lossy().into_owned(),
                    |name| name.to_string_lossy().into_owned(),
                ),
                path: path.to_string_lossy().into_owned(),
                kind,
                depth: open.len(),
                parent,
                children: Vec::new(),
                counts: Counts::of_file(kind, bytes),
                encrypted: false,
            });
            match parent {
                Some(parent) => nodes[parent].children.push(index),
                None => roots.push(index),
            }
            if kind == EntryKind::Folder {
                open.push((depth, index));
            }
            if kind == EntryKind::Archive {
                by_path.insert(path, index);
            }
        }
        // Children come after their parent, so going backwards sums each level up.
        for i in (0..nodes.len()).rev() {
            if let Some(parent) = nodes[i].parent {
                let counts = nodes[i].counts;
                nodes[parent].counts.add(counts);
            }
        }
        order(&nodes, &mut roots);
        for i in 0..nodes.len() {
            let mut children = std::mem::take(&mut nodes[i].children);
            order(&nodes, &mut children);
            nodes[i].children = children;
        }
        let (mut roles, mut sets) = (HashMap::new(), HashMap::new());
        let node_of = |path: &Path| {
            path.strip_prefix(&inventory.input)
                .ok()
                .and_then(|relative| by_path.get(relative).copied())
        };
        for found in &inventory.archives {
            let Some(node) = node_of(&found.path) else {
                continue;
            };
            let name = |path: &Path| {
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            };
            let role = match &found.missing {
                Some(first) => Role::MissingFirst {
                    first: first.clone(),
                },
                None if !found.format.lists_entries() => Role::InnerTar,
                None => {
                    sets.insert(found.path.clone(), node);
                    Role::Set {
                        path: found.path.clone(),
                        listing: Listing::Unlisted,
                    }
                }
            };
            roles.insert(node, role);
            // The later volumes, also when the first is missing.
            let first = found.missing.clone().unwrap_or_else(|| name(&found.path));
            for volume in &found.volumes {
                if let Some(node) = node_of(volume) {
                    roles.insert(
                        node,
                        Role::Volume {
                            first: first.clone(),
                        },
                    );
                }
            }
        }
        let mut tree = Self {
            nodes,
            roots,
            expanded: HashSet::new(),
            visible: Vec::new(),
            roles,
            sets,
            list_all: Vec::new(),
        };
        tree.refresh();
        tree
    }

    /// Opens or closes a folder or an archive set. Opening a set that is not listed yet
    /// returns it to list (and marks it waiting), when `can_list`; otherwise it stays closed.
    pub(super) fn toggle(&mut self, node: usize, can_list: bool) -> Option<PathBuf> {
        let kind = self.nodes.get(node)?.kind;
        let mut request = None;
        match (kind, self.roles.get_mut(&node)) {
            (EntryKind::Folder, _) => {}
            (EntryKind::Archive, Some(Role::Set { path, listing })) => {
                let opening = !self.expanded.contains(&node);
                if opening && matches!(listing, Listing::Unlisted | Listing::Failed(..)) {
                    if !can_list {
                        return None;
                    }
                    *listing = Listing::Waiting;
                    request = Some(path.clone());
                }
            }
            _ => return None,
        }
        if !self.expanded.remove(&node) {
            self.expanded.insert(node);
        }
        self.refresh();
        request
    }

    /// The archive sets that can be listed, in tree order.
    fn listable(&self) -> Vec<(usize, &PathBuf, &Listing)> {
        let mut sets: Vec<_> = self
            .roles
            .iter()
            .filter_map(|(&node, role)| match role {
                Role::Set { path, listing } => Some((node, path, listing)),
                _ => None,
            })
            .collect();
        sets.sort_by_key(|(node, _, _)| *node);
        sets
    }

    /// Some archive can be listed (a set's first volume that is not a compressed tar).
    pub(super) fn has_sets(&self) -> bool {
        !self.sets.is_empty()
    }

    /// Some archive set can be listed and is not listed yet.
    pub(super) fn can_list_all(&self) -> bool {
        self.listable()
            .iter()
            .any(|(_, _, l)| matches!(l, Listing::Unlisted | Listing::Failed(..)))
    }

    /// **List all archives**: every set is followed by the progress, and those not listed
    /// yet are marked waiting and returned to list.
    pub(super) fn start_list_all(&mut self) -> Vec<PathBuf> {
        let sets = self.listable();
        let all = sets.iter().map(|(_, path, _)| (*path).clone()).collect();
        let wanted: Vec<_> = sets
            .iter()
            .filter(|(_, _, l)| matches!(l, Listing::Unlisted | Listing::Failed(..)))
            .map(|(node, _, _)| *node)
            .collect();
        self.list_all = all;
        let mut paths = Vec::new();
        for node in wanted {
            if let Some(Role::Set { path, listing }) = self.roles.get_mut(&node) {
                *listing = Listing::Waiting;
                paths.push(path.clone());
            }
        }
        paths
    }

    /// How the last List all came along; `None` before one.
    pub(super) fn list_all(&self) -> Option<ListAll> {
        if self.list_all.is_empty() {
            return None;
        }
        let mut progress = ListAll {
            total: self.list_all.len(),
            ..ListAll::default()
        };
        for path in &self.list_all {
            match self.listing_of(path) {
                Some(Listing::Waiting | Listing::Running { .. }) => progress.running = true,
                Some(Listing::Listed(_)) => progress.done += 1,
                Some(Listing::Failed(ArchiveFailure::PasswordRequired, _)) => {
                    progress.done += 1;
                    progress.need_password += 1;
                }
                Some(Listing::Failed(..)) => {
                    progress.done += 1;
                    progress.failed += 1;
                }
                Some(Listing::Unlisted) | None => {}
            }
        }
        Some(progress)
    }

    fn listing_of(&self, archive: &Path) -> Option<&Listing> {
        match self.roles.get(self.sets.get(archive)?)? {
            Role::Set { listing, .. } => Some(listing),
            _ => None,
        }
    }

    fn listing_mut(&mut self, archive: &Path) -> Option<&mut Listing> {
        let node = *self.sets.get(archive)?;
        match self.roles.get_mut(&node)? {
            Role::Set { listing, .. } => Some(listing),
            _ => None,
        }
    }

    /// The engine lists `archive`: its attempt of all.
    pub(super) fn listing(&mut self, archive: &Path, attempt: usize, total: usize) {
        if let Some(listing) = self.listing_mut(archive) {
            *listing = Listing::Running { attempt, total };
        }
    }

    /// The engine's answer for `archive`: its contents become its subtree (built once), a
    /// failure its row's state. A stopped listing makes it unlisted again; a stopped or
    /// failed archive closes, so the next click asks again.
    pub(super) fn listed(
        &mut self,
        archive: &Path,
        result: &std::result::Result<Arc<ArchiveContents>, Failure>,
    ) {
        let Some(&node) = self.sets.get(archive) else {
            return;
        };
        let Some(listing) = self.listing_mut(archive) else {
            return;
        };
        match result {
            Ok(contents) => {
                *listing = Listing::Listed(Summary::of(contents));
                if self.nodes[node].children.is_empty() {
                    self.add_contents(node, contents);
                }
            }
            Err(failure) => {
                *listing = if failure.class == ArchiveFailure::Stopped {
                    Listing::Unlisted
                } else {
                    Listing::Failed(failure.class, failure.message.clone())
                };
                self.expanded.remove(&node);
            }
        }
        self.refresh();
    }

    /// The entries of `contents` as nodes below the archive's: a folder for each path that
    /// holds entries, listed or not (a zip often has no folder entries), files by their
    /// name's kind. Linear in the entries apart from sorting each folder's children.
    fn add_contents(&mut self, archive: usize, contents: &ArchiveContents) {
        let first = self.nodes.len();
        let depth = self.nodes[archive].depth + 1;
        let prefix = self.nodes[archive].path.clone();
        let mut folders: HashMap<String, usize> = HashMap::new();
        let mut roots = Vec::new();
        for entry in &contents.entries {
            let parts: Vec<&str> = entry
                .path
                .split(['\\', '/'])
                .filter(|part| !part.is_empty() && *part != ".")
                .collect();
            let mut parent: Option<usize> = None;
            let mut key = String::new();
            for (i, part) in parts.iter().enumerate() {
                if !key.is_empty() {
                    key.push('\\');
                }
                key.push_str(part);
                let file = i + 1 == parts.len() && !entry.is_dir;
                let existing = (!file).then(|| folders.get(&key).copied()).flatten();
                let index = match existing {
                    Some(index) => index,
                    None => {
                        let kind = if file {
                            EntryKind::of_file_name(Path::new(part))
                        } else {
                            EntryKind::Folder
                        };
                        let index = self.nodes.len();
                        self.nodes.push(Node {
                            name: (*part).to_owned(),
                            path: format!("{prefix}\\{key}"),
                            kind,
                            depth: depth + i,
                            parent: Some(parent.unwrap_or(archive)),
                            children: Vec::new(),
                            counts: Counts::of_file(kind, if file { entry.size } else { 0 }),
                            encrypted: file && entry.encrypted,
                        });
                        match parent {
                            Some(parent) => self.nodes[parent].children.push(index),
                            None => roots.push(index),
                        }
                        if !file {
                            folders.insert(key.clone(), index);
                        }
                        index
                    }
                };
                parent = Some(index);
            }
        }
        // Parents come before their children; the archive's own counts stay those of a file.
        for i in (first..self.nodes.len()).rev() {
            if let Some(parent) = self.nodes[i].parent.filter(|&p| p >= first) {
                let counts = self.nodes[i].counts;
                self.nodes[parent].counts.add(counts);
            }
        }
        for i in first..self.nodes.len() {
            if self.nodes[i].kind == EntryKind::Folder {
                let mut children = std::mem::take(&mut self.nodes[i].children);
                order(&self.nodes, &mut children);
                self.nodes[i].children = children;
            }
        }
        order(&self.nodes, &mut roots);
        self.nodes[archive].children = roots;
    }

    /// What the listed archives hold; `None` while none is listed.
    pub(super) fn in_archives(&self) -> Option<Summary> {
        let mut total = None::<Summary>;
        for role in self.roles.values() {
            if let Role::Set {
                listing: Listing::Listed(summary),
                ..
            } = role
            {
                total.get_or_insert_default().add(*summary);
            }
        }
        total
    }

    fn refresh(&mut self) {
        self.visible.clear();
        let mut pending: Vec<usize> = self.roots.iter().rev().copied().collect();
        while let Some(node) = pending.pop() {
            self.visible.push(node);
            if self.expanded.contains(&node) {
                pending.extend(self.nodes[node].children.iter().rev());
            }
        }
    }
}

/// The tree in a scroll area that draws only the rows in view. `can_list`: opening an
/// archive that is not listed yet may ask for its listing.
pub(super) fn show(
    ui: &mut egui::Ui,
    tree: &mut Tree,
    lang: Language,
    can_list: bool,
) -> Option<Action> {
    let mut toggled = None;
    let mut action = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 2.0);
        egui::ScrollArea::vertical()
            .id_salt("input_inventory")
            .scroll_source(MOUSE_SCROLL)
            .auto_shrink([false, true])
            .show_rows(ui, LIST_ROW, tree.visible.len(), |ui, rows| {
                for row in rows {
                    let node = tree.visible[row];
                    let open = tree.expanded.contains(&node);
                    let role = tree.roles.get(&node);
                    match node_row(ui, &tree.nodes[node], role, row, open, lang) {
                        Some(Click::Toggle) => toggled = Some(node),
                        Some(Click::Action(clicked)) => action = Some(clicked),
                        None => {}
                    }
                }
            });
    });
    if let Some(node) = toggled
        && let Some(archive) = tree.toggle(node, can_list)
    {
        action = Some(Action::List(archive));
    }
    action
}

enum Click {
    Toggle,
    Action(Action),
}

/// A link in a row's detail: `text` in `color`, underlined on hover.
fn link(ui: &mut egui::Ui, text: &str, color: egui::Color32) -> egui::Response {
    ui.add(
        egui::Label::new(RichText::new(text).size(12.0).color(color).underline())
            .selectable(false)
            .sense(egui::Sense::click()),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The right side of an archive set's row: its listing's state. A link may be clicked.
fn listing_detail(ui: &mut egui::Ui, listing: &Listing, lang: Language) -> Option<Action> {
    let s = i18n::tr(lang);
    let label = |ui: &mut egui::Ui, text: String, color| {
        ui.add(
            egui::Label::new(RichText::new(text).size(12.0).color(color))
                .selectable(false)
                .wrap_mode(egui::TextWrapMode::Extend),
        )
    };
    match listing {
        Listing::Unlisted => None,
        Listing::Waiting => {
            label(ui, s.arc_waiting.into(), MUTED);
            spinner(ui, false);
            None
        }
        Listing::Running { attempt, total } => {
            label(ui, i18n::archive_listing(lang, *attempt, *total), MUTED);
            spinner(ui, true);
            None
        }
        Listing::Listed(summary) => {
            label(
                ui,
                i18n::archive_summary(lang, summary.images, summary.videos, summary.unpacked),
                MUTED,
            );
            None
        }
        Listing::Failed(ArchiveFailure::PasswordRequired, message) => {
            let manage = link(ui, s.arc_manage_passwords, BLUE).clicked();
            label(ui, s.arc_password_required.into(), AMBER).on_hover_text(message);
            manage.then_some(Action::ManagePasswords)
        }
        Listing::Failed(ArchiveFailure::ToolMissing, message) => {
            link(ui, s.arc_tool_missing, AMBER)
                .on_hover_text(message)
                .clicked()
                .then_some(Action::SetUpTools)
        }
        Listing::Failed(ArchiveFailure::Corrupt, message) => {
            label(ui, s.arc_corrupt.into(), AMBER).on_hover_text(message);
            None
        }
        Listing::Failed(_, message) => {
            label(ui, s.arc_not_listed.into(), AMBER).on_hover_text(message);
            None
        }
    }
}

/// One row: indent, chevron (folders and archive sets), icon, name; on the right what a
/// folder holds, a file's size, or an archive's listing.
fn node_row(
    ui: &mut egui::Ui,
    node: &Node,
    role: Option<&Role>,
    row: usize,
    open: bool,
    lang: Language,
) -> Option<Click> {
    let folder = node.kind == EntryKind::Folder;
    let set = matches!(role, Some(Role::Set { .. }));
    let opens = folder || set;
    let mut action = None;
    let response = list_row(ui, row, opens, |ui| {
        let muted = |ui: &mut egui::Ui, text: String, color| {
            ui.add(
                egui::Label::new(RichText::new(text).size(12.0).color(color))
                    .selectable(false)
                    .wrap_mode(egui::TextWrapMode::Extend),
            )
        };
        let size = archive::size(node.counts.bytes);
        match role {
            _ if folder => {
                let c = node.counts;
                let text =
                    i18n::folder_counts(lang, c.images, c.videos, c.archives, c.others, c.bytes);
                muted(ui, text, MUTED);
            }
            Some(Role::Set { listing, .. }) => {
                muted(ui, size, MUTED);
                action = listing_detail(ui, listing, lang);
            }
            Some(Role::InnerTar) => {
                muted(ui, size, MUTED);
                muted(ui, i18n::tr(lang).arc_inner_tar.into(), MUTED);
            }
            Some(Role::Volume { first }) => {
                muted(ui, size, MUTED);
                muted(ui, i18n::archive_volume_of(lang, first), MUTED);
            }
            Some(Role::MissingFirst { first }) => {
                muted(ui, size, MUTED);
                muted(ui, i18n::archive_first_missing(lang, first), AMBER);
            }
            None => {
                muted(ui, size, MUTED);
            }
        }
        if node.kind == EntryKind::Archive {
            tag(ui, "ARC", VIOLET);
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add_space(node.depth as f32 * INDENT);
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
            if opens {
                chevron(ui, rect, open);
            }
            let (glyph, color) = kind_icon(node.kind, open);
            ui.add(
                egui::Label::new(RichText::new(glyph).size(14.0).color(color)).selectable(false),
            );
            // Before the name, which takes the rest of the row and may be cut short.
            if node.encrypted {
                ui.add(
                    egui::Label::new(RichText::new("🔒").size(11.0).color(MUTED)).selectable(false),
                )
                .on_hover_text(i18n::tr(lang).arc_encrypted_tip);
            }
            let name = RichText::new(&node.name);
            let name = if folder { name.strong() } else { name };
            ui.add(
                egui::Label::new(name)
                    .selectable(false)
                    .truncate()
                    .show_tooltip_when_elided(false),
            )
            .on_hover_text(&node.path);
        });
    });
    match action {
        Some(action) => Some(Click::Action(action)),
        None => (opens && response.clicked()).then_some(Click::Toggle),
    }
}

/// A small filled triangle: right when closed, down when open.
fn chevron(ui: &egui::Ui, rect: egui::Rect, open: bool) {
    let c = rect.center();
    let points = if open {
        vec![
            c + Vec2::new(-4.0, -2.0),
            c + Vec2::new(4.0, -2.0),
            c + Vec2::new(0.0, 3.0),
        ]
    } else {
        vec![
            c + Vec2::new(-2.0, -4.0),
            c + Vec2::new(3.0, 0.0),
            c + Vec2::new(-2.0, 4.0),
        ]
    };
    ui.painter().add(egui::Shape::convex_polygon(
        points,
        MUTED,
        egui::Stroke::NONE,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use batch_mover::archive::{Entry, Format, Found};

    fn inventory(entries: &[(&str, EntryKind, u64)]) -> Inventory {
        Inventory {
            input: PathBuf::from(r"C:\in"),
            top_level_folders: 0,
            images: 0,
            videos: 0,
            image_bytes: 0,
            video_bytes: 0,
            archive_sets: 0,
            entries: entries.iter().map(|e| PathBuf::from(e.0)).collect(),
            kinds: entries.iter().map(|e| e.1).collect(),
            sizes: entries.iter().map(|e| e.2).collect(),
            others: Vec::new(),
            other_bytes: 0,
            archives: Vec::new(),
        }
    }

    fn names(tree: &Tree) -> Vec<String> {
        tree.visible
            .iter()
            .map(|&n| format!("{}{}", "  ".repeat(tree.nodes[n].depth), tree.nodes[n].name))
            .collect()
    }

    #[test]
    fn folders_come_first_start_closed_and_sum_up_what_they_hold() {
        use EntryKind::*;
        let tree = &mut Tree::new(&inventory(&[
            (r"Album", Folder, 0),
            (r"Album\b.jpg", Image, 100),
            (r"Album\Sub", Folder, 0),
            (r"Album\Sub\clip.mp4", Video, 1000),
            (r"Album\a.png", Image, 10),
            (r"Album\notes.txt", Other, 1),
            (r"Empty", Folder, 0),
            (r"set.part1.rar", Archive, 5000),
            (r"Zeta.jpg", Image, 7),
        ]));
        assert_eq!(names(tree), ["Album", "Empty", "set.part1.rar", "Zeta.jpg"]);
        let album = tree.visible[0];
        assert_eq!(
            tree.nodes[album].counts,
            Counts {
                images: 2,
                videos: 1,
                archives: 0,
                others: 1,
                bytes: 1111,
            }
        );
        assert_eq!(tree.nodes[tree.visible[1]].counts, Counts::default());

        tree.toggle(album, true);
        assert_eq!(
            names(tree),
            [
                "Album",
                "  Sub",
                "  a.png",
                "  b.jpg",
                "  notes.txt",
                "Empty",
                "set.part1.rar",
                "Zeta.jpg",
            ]
        );
        let sub = tree.visible[1];
        tree.toggle(sub, true);
        assert_eq!(names(tree)[2], "    clip.mp4");
        // Closing the album hides its open subfolder too, and remembers it is open.
        tree.toggle(album, true);
        assert_eq!(names(tree).len(), 4);
        tree.toggle(album, true);
        assert_eq!(names(tree).len(), 9);
        // A file is no folder to open, nor an archive the scan did not find as a set.
        let file = tree.visible[8];
        assert_eq!(tree.toggle(file, true), None);
        let archive = tree.visible[7];
        assert_eq!(tree.toggle(archive, true), None);
        assert_eq!(names(tree).len(), 9);
    }

    fn found(path: &str, format: Format, volumes: &[&str], missing: Option<&str>) -> Found {
        Found {
            path: PathBuf::from(r"C:\in").join(path),
            volumes: volumes
                .iter()
                .map(|v| PathBuf::from(r"C:\in").join(v))
                .collect(),
            name: String::new(),
            format,
            missing: missing.map(str::to_owned),
        }
    }

    fn entry(path: &str, size: u64, is_dir: bool, encrypted: bool) -> Entry {
        Entry {
            path: path.into(),
            size,
            is_dir,
            encrypted,
        }
    }

    /// Input with a RAR set of two volumes in a folder, a zip, a compressed tar and a set
    /// without its first volume.
    fn archives() -> Tree {
        use EntryKind::*;
        let mut inv = inventory(&[
            (r"Album", Folder, 0),
            (r"Album\set.part1.rar", Archive, 4000),
            (r"Album\set.part2.rar", Archive, 1000),
            (r"lone.part2.rar", Archive, 300),
            (r"photos.zip", Archive, 900),
            (r"backup.tar.gz", Archive, 50),
        ]);
        inv.archives = vec![
            found(
                r"Album\set.part1.rar",
                Format::Rar,
                &[r"Album\set.part2.rar"],
                None,
            ),
            found(r"lone.part2.rar", Format::Rar, &[], Some("lone.part1.rar")),
            found(r"photos.zip", Format::Zip, &[], None),
            found(r"backup.tar.gz", Format::TarGz, &[], None),
        ];
        Tree::new(&inv)
    }

    #[test]
    fn an_archive_opens_once_listed_into_a_subtree_in_the_same_row_style() {
        let tree = &mut archives();
        let zip = PathBuf::from(r"C:\in\photos.zip");
        assert_eq!(
            names(tree),
            ["Album", "backup.tar.gz", "lone.part2.rar", "photos.zip"]
        );
        // Only the sets that can be listed open; the others say why.
        let row = |tree: &Tree, name: &str| {
            *tree
                .visible
                .iter()
                .find(|&&n| tree.nodes[n].name == name)
                .unwrap()
        };
        let (tar, lone) = (row(tree, "backup.tar.gz"), row(tree, "lone.part2.rar"));
        assert_eq!(tree.roles[&tar], Role::InnerTar);
        assert_eq!(
            tree.roles[&lone],
            Role::MissingFirst {
                first: "lone.part1.rar".into()
            }
        );
        assert_eq!(tree.toggle(tar, true), None);
        assert_eq!(tree.toggle(lone, true), None);
        tree.toggle(row(tree, "Album"), true);
        let part2 = row(tree, "set.part2.rar");
        assert_eq!(
            tree.roles[&part2],
            Role::Volume {
                first: "set.part1.rar".into()
            }
        );
        // Opening an unlisted set asks for it, unless listing is not possible now.
        let photos = row(tree, "photos.zip");
        assert_eq!(tree.toggle(photos, false), None);
        assert!(!tree.expanded.contains(&photos));
        assert_eq!(tree.toggle(photos, true), Some(zip.clone()));
        assert_eq!(tree.listing_of(&zip), Some(&Listing::Waiting));
        tree.listing(&zip, 2, 3);
        assert_eq!(
            tree.listing_of(&zip),
            Some(&Listing::Running {
                attempt: 2,
                total: 3
            })
        );
        // Folders that only appear in paths are made, files go by their name's kind.
        let contents = ArchiveContents::new(vec![
            entry(r"Trip\Day 2\clip.MOV", 1000, false, false),
            entry(r"Trip", 0, true, false),
            entry(r"Trip\写真.jpg", 100, false, true),
            entry("readme.txt", 5, false, false),
            entry("Trip/Day 1/b.png", 20, false, false),
        ]);
        tree.listed(&zip, &Ok(Arc::new(contents)));
        let before = names(tree);
        assert_eq!(
            &before[before.len() - 3..],
            ["photos.zip", "  Trip", "  readme.txt"]
        );
        let trip = row(tree, "Trip");
        assert_eq!(
            tree.nodes[trip].counts,
            Counts {
                images: 2,
                videos: 1,
                archives: 0,
                others: 0,
                bytes: 1120,
            }
        );
        // The archive row keeps its own size.
        assert_eq!(tree.nodes[photos].counts.bytes, 900);
        tree.toggle(trip, true);
        let shown = names(tree);
        assert_eq!(
            &shown[shown.len() - 5..],
            [
                "  Trip",
                "    Day 1",
                "    Day 2",
                "    写真.jpg",
                "  readme.txt"
            ]
        );
        let photo = row(tree, "写真.jpg");
        assert!(tree.nodes[photo].encrypted);
        assert_eq!(tree.nodes[photo].kind, EntryKind::Image);
        assert_eq!(tree.nodes[photo].path, r"photos.zip\Trip\写真.jpg");
        // Closed and opened again: no new listing.
        assert_eq!(tree.toggle(photos, true), None);
        assert_eq!(tree.toggle(photos, true), None);
        assert_eq!(names(tree), shown);
    }

    #[test]
    fn list_all_follows_every_set_and_the_header_counts_only_listed_archives() {
        let tree = &mut archives();
        assert_eq!(tree.in_archives(), None);
        assert!(tree.can_list_all());
        let set = PathBuf::from(r"C:\in\Album\set.part1.rar");
        let zip = PathBuf::from(r"C:\in\photos.zip");
        assert_eq!(tree.start_list_all(), [set.clone(), zip.clone()]);
        assert!(!tree.can_list_all());
        let progress = tree.list_all().unwrap();
        assert_eq!(
            (progress.done, progress.total, progress.running),
            (0, 2, true)
        );
        tree.listed(
            &zip,
            &Ok(Arc::new(ArchiveContents::new(vec![
                entry("a.jpg", 300, false, false),
                entry("b.mp4", 700, false, false),
                entry("c.txt", 9, false, false),
            ]))),
        );
        assert_eq!(
            tree.in_archives(),
            Some(Summary {
                images: 1,
                videos: 1,
                bytes: 1000,
                unpacked: 1009
            })
        );
        tree.listed(
            &set,
            &Err(Failure::new(
                ArchiveFailure::PasswordRequired,
                "Password required.",
            )),
        );
        assert_eq!(
            tree.list_all(),
            Some(ListAll {
                done: 2,
                total: 2,
                running: false,
                need_password: 1,
                failed: 0
            })
        );
        // A failed set can be listed again; a stopped one is back to unlisted.
        assert!(tree.can_list_all());
        assert_eq!(tree.start_list_all(), std::slice::from_ref(&set));
        tree.listed(
            &set,
            &Err(Failure::new(ArchiveFailure::Stopped, "Stopped.")),
        );
        assert_eq!(tree.listing_of(&set), Some(&Listing::Unlisted));
        let progress = tree.list_all().unwrap();
        assert_eq!((progress.done, progress.running), (1, false));
        // An answer for an archive of an older scan changes nothing.
        tree.listed(
            Path::new(r"C:\in\gone.zip"),
            &Err(Failure::new(ArchiveFailure::Corrupt, "x")),
        );
        assert_eq!(tree.in_archives().unwrap().images, 1);
    }

    #[test]
    fn a_large_archive_builds_once_and_shows_only_open_folders() {
        let tree = &mut archives();
        let zip = PathBuf::from(r"C:\in\photos.zip");
        let entries: Vec<_> = (0..40_000)
            .map(|i| entry(&format!("F{}\\p{i}.jpg", i % 200), 1, false, false))
            .collect();
        tree.toggle(tree.sets[&zip], true);
        tree.listed(&zip, &Ok(Arc::new(ArchiveContents::new(entries))));
        // The archive's 200 folders are shown, not their 40,000 files.
        assert_eq!(tree.visible.len(), 4 + 200);
        assert_eq!(tree.in_archives().unwrap().images, 40_000);
        let folder = tree.visible[4];
        assert_eq!(tree.nodes[folder].counts.images, 200);
    }
}
