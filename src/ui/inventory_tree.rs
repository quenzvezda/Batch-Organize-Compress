//! The Input inventory as a folder tree.
//!
//! Built once per scan from `Inventory::entries`, `kinds` and `sizes` (walk order: each
//! folder before its contents), so a frame only draws the rows in view. The top level holds
//! the first-level folders, then the archives and other files of Input itself. A folder row
//! shows what lies below it (images, videos, archive and other files, bytes) and opens on a
//! click; folders start closed, and a new scan starts a new tree.
use super::{
    LIST_ROW, MOUSE_SCROLL, MUTED, RichText, VIOLET, Vec2, egui, i18n, kind_icon, list_row, tag,
};
use batch_mover::{
    archive,
    input::{EntryKind, Inventory},
    settings::Language,
};
use std::collections::HashSet;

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

#[derive(Debug)]
pub(super) struct Node {
    name: String,
    /// Relative to Input, for the tooltip.
    path: String,
    kind: EntryKind,
    depth: usize,
    parent: Option<usize>,
    /// Folders first, then files, each by name without case.
    children: Vec<usize>,
    counts: Counts,
}

#[derive(Debug, Default)]
pub(super) struct Tree {
    nodes: Vec<Node>,
    roots: Vec<usize>,
    expanded: HashSet<usize>,
    /// The rows shown, in order: the top level and the contents of open folders.
    visible: Vec<usize>,
}

impl Tree {
    pub(super) fn new(inventory: &Inventory) -> Self {
        let mut nodes: Vec<Node> = Vec::with_capacity(inventory.entries.len());
        let mut roots = Vec::new();
        // The folders that contain the next entry: (depth, node).
        let mut open: Vec<(usize, usize)> = Vec::new();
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
            });
            match parent {
                Some(parent) => nodes[parent].children.push(index),
                None => roots.push(index),
            }
            if kind == EntryKind::Folder {
                open.push((depth, index));
            }
        }
        // Children come after their parent, so going backwards sums each level up.
        for i in (0..nodes.len()).rev() {
            if let Some(parent) = nodes[i].parent {
                let counts = nodes[i].counts;
                nodes[parent].counts.add(counts);
            }
        }
        let order = |nodes: &[Node], list: &mut Vec<usize>| {
            list.sort_by_cached_key(|&n| {
                (
                    nodes[n].kind != EntryKind::Folder,
                    nodes[n].name.to_lowercase(),
                )
            });
        };
        order(&nodes, &mut roots);
        for i in 0..nodes.len() {
            let mut children = std::mem::take(&mut nodes[i].children);
            order(&nodes, &mut children);
            nodes[i].children = children;
        }
        let mut tree = Self {
            nodes,
            roots,
            expanded: HashSet::new(),
            visible: Vec::new(),
        };
        tree.refresh();
        tree
    }

    /// Opens or closes a folder.
    pub(super) fn toggle(&mut self, node: usize) {
        if self
            .nodes
            .get(node)
            .is_none_or(|n| n.kind != EntryKind::Folder)
        {
            return;
        }
        if !self.expanded.remove(&node) {
            self.expanded.insert(node);
        }
        self.refresh();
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

/// The tree in a scroll area that draws only the rows in view.
pub(super) fn show(ui: &mut egui::Ui, tree: &mut Tree, lang: Language) {
    let mut toggled = None;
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
                    if node_row(ui, &tree.nodes[node], row, open, lang) {
                        toggled = Some(node);
                    }
                }
            });
    });
    if let Some(node) = toggled {
        tree.toggle(node);
    }
}

/// One row: indent, chevron (folders), icon, name; on the right what a folder holds, or a
/// file's size. True when a folder row was clicked.
fn node_row(ui: &mut egui::Ui, node: &Node, row: usize, open: bool, lang: Language) -> bool {
    let folder = node.kind == EntryKind::Folder;
    let response = list_row(ui, row, folder, |ui| {
        let detail = if folder {
            let c = node.counts;
            i18n::folder_counts(lang, c.images, c.videos, c.archives, c.others, c.bytes)
        } else {
            archive::size(node.counts.bytes)
        };
        ui.add(
            egui::Label::new(RichText::new(detail).size(12.0).color(MUTED))
                .selectable(false)
                .wrap_mode(egui::TextWrapMode::Extend),
        );
        if node.kind == EntryKind::Archive {
            tag(ui, "ARC", VIOLET);
        }
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add_space(node.depth as f32 * INDENT);
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
            if folder {
                chevron(ui, rect, open);
            }
            let (glyph, color) = kind_icon(node.kind, open);
            ui.add(
                egui::Label::new(RichText::new(glyph).size(14.0).color(color)).selectable(false),
            );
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
    folder && response.clicked()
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
    use std::path::PathBuf;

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

        tree.toggle(album);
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
        tree.toggle(sub);
        assert_eq!(names(tree)[2], "    clip.mp4");
        // Closing the album hides its open subfolder too, and remembers it is open.
        tree.toggle(album);
        assert_eq!(names(tree).len(), 4);
        tree.toggle(album);
        assert_eq!(names(tree).len(), 9);
        // A file is no folder to open.
        let file = tree.visible[8];
        tree.toggle(file);
        assert_eq!(names(tree).len(), 9);
    }
}
