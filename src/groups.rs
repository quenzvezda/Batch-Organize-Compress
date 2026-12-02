//! The queue's overview: one group per first-level parent of the plan. Each first-level
//! source folder is a group, each archive is one (its extraction and the files extracted
//! from it, which land in the first-level folder reserved for it at the scan), and the files
//! directly in the source root form "Root files". Built once per snapshot, so the queue
//! panel draws thousands of files without walking the session per row and frame.
use crate::{model::*, paths::display};
use std::{
    cmp::Ordering,
    path::{Path, PathBuf},
};

/// The queue tabs. In the overview they decide which groups appear and what they count; in a
/// group they filter its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    Images,
    Videos,
    Failed,
}
impl Filter {
    pub const ALL: [Filter; 4] = [Filter::All, Filter::Images, Filter::Videos, Filter::Failed];
    fn index(self) -> usize {
        self as usize
    }
    pub fn matches(self, job: &Job) -> bool {
        match self {
            Filter::All => true,
            Filter::Images => media(job) == Some(Kind::Image),
            Filter::Videos => media(job) == Some(Kind::Video),
            Filter::Failed => matches!(job.state, JobState::Failed(_)),
        }
    }
}

/// The media type a job counts under in the Images and Videos tabs. A copy counts by its
/// extension; copied non-media files and archives appear under All files only.
pub fn media(job: &Job) -> Option<Kind> {
    match job.kind {
        Kind::Copy => media_kind(&job.input),
        Kind::Archive => None,
        kind => Some(kind),
    }
}

/// Which group a job belongs to. Archives and source folders share one namespace: an
/// archive's folder name is reserved at the scan, so no source entry has it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// Files directly in the source root.
    Root,
    /// A first-level folder of the output, named after a source folder or an archive.
    Folder(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    Folder,
    Archive,
    Root,
}

/// What a group's files count under one filter. The archive job itself is not a file: it
/// adds only to `failed` when it failed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub total: usize,
    pub completed: usize,
    /// Converted or copied, waiting for the finalization to publish it.
    pub staged: usize,
    pub failed: usize,
    pub pending: usize,
    /// A running file of this group and filter (the last in queue order).
    pub running: Option<usize>,
    /// How many of its files run now (several image or copy jobs run in parallel).
    pub in_flight: usize,
}
impl Counts {
    /// Completed, staged or failed: what the group's progress bar and `done/total` count.
    pub fn done(&self) -> usize {
        self.completed + self.staged
    }
    fn add(&mut self, index: usize, job: &Job) {
        let failed = matches!(job.state, JobState::Failed(_));
        self.failed += usize::from(failed);
        if job.kind == Kind::Archive {
            return;
        }
        match &job.state {
            JobState::Failed(_) => {}
            JobState::Pending => self.pending += 1,
            JobState::Running => {
                self.running = Some(index);
                self.in_flight += 1;
            }
            JobState::Staged => self.staged += 1,
            JobState::Completed => self.completed += 1,
        }
        self.total += 1;
    }
}

/// The status chip of a group row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pending,
    /// The group's archive is being extracted.
    Extracting,
    /// The archive is extracted, and its files are planned once every archive is done.
    Extracted,
    /// The archive failed, with its class (e.g. Password required).
    ArchiveFailed(ArchiveFailure),
    /// One of its files runs now: a conversion (a video's date restore included).
    Converting,
    Copying,
    /// Partly done while the batch is paused.
    Paused,
    /// Nothing left to convert or copy; the finalization still has to publish some files.
    Converted {
        copied: bool,
    },
    Done,
    /// Nothing left to run and some files failed.
    NeedsAttention,
}

#[derive(Debug, Clone)]
pub struct Group {
    pub key: Key,
    pub name: String,
    pub kind: GroupKind,
    /// The archive job of an archive group.
    pub archive: Option<usize>,
    /// Indexes into `Session::jobs` in queue order: the archive job first, then its files.
    pub jobs: Vec<usize>,
    /// Counts per filter, indexed like `Filter::ALL`.
    counts: [Counts; 4],
    /// Where the group's files go: `→ Album A 1..100.jpg` with Rename, else the folder.
    pub preview: String,
}
impl Group {
    pub fn counts(&self, filter: Filter) -> &Counts {
        &self.counts[filter.index()]
    }
    /// Shown in the overview under `filter`: every group under All files, otherwise only the
    /// groups with a matching file (or a failure, under Failed).
    pub fn visible(&self, filter: Filter) -> bool {
        let counts = self.counts(filter);
        filter == Filter::All || counts.total > 0 || counts.failed > 0
    }
    /// The status chip under `filter`, given the session it was built from.
    pub fn status(&self, s: &Session, filter: Filter) -> Status {
        if let Some(archive) = self.archive.map(|i| &s.jobs[i])
            && filter.matches(archive)
        {
            match &archive.state {
                JobState::Pending => return Status::Pending,
                JobState::Running => return Status::Extracting,
                JobState::Failed(_) => {
                    return Status::ArchiveFailed(archive.failure.unwrap_or(ArchiveFailure::Other));
                }
                JobState::Staged | JobState::Completed if s.extracting => {
                    return Status::Extracted;
                }
                JobState::Staged | JobState::Completed => {}
            }
        }
        let counts = self.counts(filter);
        if let Some(running) = counts.running {
            return if s.jobs[running].kind == Kind::Copy {
                Status::Copying
            } else {
                Status::Converting
            };
        }
        if counts.pending > 0 {
            let started = counts.done() + counts.failed > 0;
            return if started && s.state == BatchState::Paused {
                Status::Paused
            } else {
                Status::Pending
            };
        }
        if counts.staged > 0 {
            return Status::Converted {
                copied: !s.config.convert,
            };
        }
        if counts.failed > 0 {
            Status::NeedsAttention
        } else {
            Status::Done
        }
    }
    /// The folder the group's files go to, which its Open output folder opens: its folder
    /// directly below Output (the key is the first component of its jobs' outputs), Output
    /// itself for Root files, or the target folder in Input of a standalone extraction.
    pub fn output_folder(&self, s: &Session) -> PathBuf {
        if s.archive_setup.is_some()
            && let Some(index) = self.archive
        {
            return s.jobs[index].output.clone();
        }
        match &self.key {
            Key::Root => s.config.output.clone(),
            Key::Folder(name) => s.config.output.join(name),
        }
    }
    /// The jobs of this group that `filter` shows, in queue order.
    pub fn filtered<'a>(
        &'a self,
        s: &'a Session,
        filter: Filter,
    ) -> impl Iterator<Item = usize> + 'a {
        self.jobs
            .iter()
            .copied()
            .filter(move |&i| filter.matches(&s.jobs[i]))
    }
}

/// The groups of a session in natural order of their names, "Root files" last, and which
/// group each job belongs to. Built once per snapshot.
#[derive(Debug, Clone, Default)]
pub struct Overview {
    pub groups: Vec<Group>,
    /// The group of each job, indexed like `Session::jobs`.
    pub of_job: Vec<usize>,
    /// The jobs running now and their groups, in queue order: several image or copy jobs, or
    /// one video or archive.
    pub running: Vec<(usize, usize)>,
    /// Tab counts over the whole session, indexed like `Filter::ALL`.
    totals: [usize; 4],
}
impl Overview {
    pub fn new(s: &Session) -> Self {
        // Files from an archive take its key, looked up by ID so the build stays linear.
        let archives: std::collections::HashMap<uuid::Uuid, Key> =
            s.archives().map(|job| (job.id, key(s, job))).collect();
        let keys: Vec<Key> = s
            .jobs
            .iter()
            .map(|job| match job.archive.and_then(|id| archives.get(&id)) {
                Some(key) => key.clone(),
                None => key(s, job),
            })
            .collect();
        let mut order: Vec<&Key> = Vec::new();
        {
            let mut seen = std::collections::HashSet::new();
            for key in &keys {
                if seen.insert(key) {
                    order.push(key);
                }
            }
        }
        order.sort_by(|a, b| compare(a, b));
        let position: std::collections::HashMap<&Key, usize> =
            order.iter().enumerate().map(|(i, k)| (*k, i)).collect();
        let mut groups: Vec<Group> = order
            .iter()
            .map(|key| Group {
                key: (*key).clone(),
                name: match key {
                    Key::Root => "Root files".to_owned(),
                    Key::Folder(name) => name.clone(),
                },
                kind: match key {
                    Key::Root => GroupKind::Root,
                    Key::Folder(_) => GroupKind::Folder,
                },
                archive: None,
                jobs: Vec::new(),
                counts: Default::default(),
                preview: String::new(),
            })
            .collect();
        let mut of_job = Vec::with_capacity(s.jobs.len());
        let mut totals = [0; 4];
        let mut running = Vec::new();
        for (index, (job, key)) in s.jobs.iter().zip(&keys).enumerate() {
            let at = position[key];
            of_job.push(at);
            let group = &mut groups[at];
            if job.kind == Kind::Archive {
                group.kind = GroupKind::Archive;
                group.archive = Some(index);
                group.jobs.insert(0, index);
            } else {
                group.jobs.push(index);
            }
            if job.state == JobState::Running {
                running.push((index, at));
            }
            for filter in Filter::ALL {
                if filter.matches(job) {
                    group.counts[filter.index()].add(index, job);
                    totals[filter.index()] += 1;
                }
            }
        }
        for group in &mut groups {
            group.preview = preview(s, group);
        }
        Self {
            groups,
            of_job,
            running,
            totals,
        }
    }
    /// The number on a tab: every job of the session that `filter` shows.
    pub fn total(&self, filter: Filter) -> usize {
        self.totals[filter.index()]
    }
    pub fn find(&self, key: &Key) -> Option<usize> {
        self.groups.iter().position(|g| &g.key == key)
    }
}

/// Standalone extractions each get their own folder relative to Input. Conversion jobs
/// are grouped under the first folder below Output, or under Root files.
fn key(s: &Session, job: &Job) -> Key {
    if job.kind == Kind::Archive && s.archive_setup.is_some() {
        let relative = job
            .output
            .strip_prefix(&s.config.input)
            .unwrap_or_else(|_| Path::new(job.output.file_name().unwrap_or_default()));
        return Key::Folder(relative.to_string_lossy().into_owned());
    }
    let relative = job
        .output
        .strip_prefix(&s.config.output)
        .unwrap_or(&job.output);
    let mut parts = relative.components();
    match (parts.next(), parts.next(), job.kind) {
        (Some(first), _, Kind::Archive) | (Some(first), Some(_), _) => {
            Key::Folder(first.as_os_str().to_string_lossy().into_owned())
        }
        _ => Key::Root,
    }
}

/// Natural order of the names, as the planner orders the files; the root files come last.
fn compare(a: &Key, b: &Key) -> Ordering {
    match (a, b) {
        (Key::Root, Key::Root) => Ordering::Equal,
        (Key::Root, _) => Ordering::Greater,
        (_, Key::Root) => Ordering::Less,
        (Key::Folder(a), Key::Folder(b)) => crate::planner::natural(a, b),
    }
}

/// Where a group's files go. With Rename, the files directly in a first-level folder are
/// numbered `<folder> 1..n`, so the preview is that range with the extensions:
/// `→ Album A 1..100.jpg`, plus how many keep their names in subfolders. Without Rename, and
/// for the root files, it is the destination folder.
fn preview(s: &Session, group: &Group) -> String {
    let folder = group.output_folder(s);
    let shown = display(&folder);
    if s.archive_setup.is_some() && group.archive.is_some() {
        return format!("→ {shown}");
    }
    let files: Vec<&Job> = group
        .jobs
        .iter()
        .map(|&i| &s.jobs[i])
        .filter(|j| j.kind != Kind::Archive)
        .collect();
    if !s.config.rename || group.key == Key::Root || files.is_empty() {
        return format!("→ {shown}");
    }
    let mut numbered = 0;
    let mut extensions: Vec<String> = Vec::new();
    for job in &files {
        if job.output.parent() == Some(folder.as_path()) {
            numbered += 1;
            let extension = job
                .output
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            if !extensions.contains(&extension) {
                extensions.push(extension);
            }
        }
    }
    let nested = files.len() - numbered;
    let mut text = match (numbered, extensions.as_slice()) {
        (0, _) => format!("→ {shown}"),
        (1, [extension]) => format!("→ {} 1{extension}", group.name),
        (n, [extension]) => format!("→ {} 1..{n}{extension}", group.name),
        (n, many) => format!(
            "→ {} 1..{n} ({})",
            group.name,
            many.iter()
                .map(|e| if e.is_empty() { "no extension" } else { e })
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    if numbered > 0 && nested > 0 {
        text.push_str(&format!(" · {nested} in subfolders keep their names"));
    }
    text
}

/// The work the queue shows as in progress: the active group rows, their chips, the
/// spinners and "Converting N files". Several image or copy jobs can run at once; every
/// group with a running file is active, and the current file is the one that started last
/// (`Show current` opens its group). A running batch can report no running job between two
/// files (a file that fails to start, one already published before a crash, a moment
/// without a free slot), so this is kept across such snapshots instead of blinking: the
/// file that ran last stays the current one until the next starts, and its group stays
/// active while it has pending files. It ends when the batch pauses, finishes or stops, or
/// when nothing is left to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    current: Option<Current>,
    /// Groups with a running file, in queue order, or the current file's group between two
    /// files.
    groups: Vec<usize>,
    /// The jobs running in the latest snapshot, to tell which one started last.
    running: Vec<uuid::Uuid>,
}

/// The file the queue shows as current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Current {
    pub job: uuid::Uuid,
    /// Its index into `Session::jobs` in the latest snapshot.
    pub index: usize,
    /// Its kind and step while it ran: a finished date restore leaves the job at
    /// `Step::Convert`.
    pub kind: Kind,
    pub step: Step,
    /// Running in the latest snapshot; false between it and the next file.
    pub running: bool,
    /// Its group in the latest overview while that group is active.
    group: Option<usize>,
    /// The media type it counts under, for the Images and Videos tabs.
    media: Option<Kind>,
}

impl Activity {
    /// After each snapshot, with the overview built from it.
    pub fn sync(&mut self, s: &Session, overview: &Overview) {
        let previous = self.current.take();
        let seen = std::mem::take(&mut self.running);
        self.groups.clear();
        if !matches!(
            s.state,
            BatchState::Running | BatchState::Pausing | BatchState::Finalizing
        ) {
            return;
        }
        if !overview.running.is_empty() {
            self.running = overview
                .running
                .iter()
                .map(|&(i, _)| s.jobs[i].id)
                .collect();
            for &(_, group) in &overview.running {
                if !self.groups.contains(&group) {
                    self.groups.push(group);
                }
            }
            // The latest start: a job that was not running before, the last in queue order
            // (jobs start in that order); else the current one while it still runs; else the
            // last running one.
            let started = overview
                .running
                .iter()
                .rev()
                .find(|&&(i, _)| !seen.contains(&s.jobs[i].id));
            let kept = previous.as_ref().and_then(|c| {
                overview
                    .running
                    .iter()
                    .find(|&&(i, _)| s.jobs[i].id == c.job)
            });
            let &(index, group) = started
                .or(kept)
                .or(overview.running.last())
                .expect("running is not empty");
            let job = &s.jobs[index];
            self.current = Some(Current {
                job: job.id,
                index,
                kind: job.kind,
                step: job.step,
                running: true,
                group: Some(group),
                media: media(job),
            });
            return;
        }
        // Between two files: keep the last one while something is left to run.
        if !s.jobs.iter().any(|j| j.state == JobState::Pending) {
            return;
        }
        let Some(mut current) = previous else {
            return;
        };
        let Some(index) = s.jobs.iter().position(|j| j.id == current.job) else {
            return;
        };
        let group = overview.of_job[index];
        current.index = index;
        current.running = false;
        current.group = (overview.groups[group].counts(Filter::All).pending > 0).then_some(group);
        self.groups.extend(current.group);
        self.current = Some(current);
    }
    pub fn current(&self) -> Option<&Current> {
        self.current.as_ref()
    }
    /// The group of the current file while it is active.
    pub fn group(&self) -> Option<usize> {
        self.current.as_ref().and_then(|c| c.group)
    }
    /// Whether the group at `index` is highlighted: a file of it runs, or it held the last
    /// file between two files.
    pub fn is_active(&self, index: usize) -> bool {
        self.groups.contains(&index)
    }
    /// How many files run in the latest snapshot.
    pub fn running(&self) -> usize {
        self.running.len()
    }
    /// The status chip of the group at `index`: between two files the active group keeps
    /// its in-progress chip instead of falling back to Pending for a moment.
    pub fn status(&self, index: usize, group: &Group, s: &Session, filter: Filter) -> Status {
        let status = group.status(s, filter);
        let Some(current) = self.current.as_ref() else {
            return status;
        };
        let shown = match filter {
            Filter::All => true,
            Filter::Images => current.media == Some(Kind::Image),
            Filter::Videos => current.media == Some(Kind::Video),
            Filter::Failed => false,
        };
        if current.running || current.group != Some(index) || status != Status::Pending || !shown {
            return status;
        }
        match current.kind {
            Kind::Copy => Status::Copying,
            Kind::Image | Kind::Video => Status::Converting,
            // An extracted archive whose files were just planned: none of them runs yet.
            Kind::Archive => status,
        }
    }
}
/// Which view of the queue is open: the overview, or one group. Kept by key across
/// snapshots, so a growing or changing queue keeps the group open; a group that disappears
/// (Edit setup, a new scan) returns to the overview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Navigation {
    open: Option<Key>,
}
impl Navigation {
    pub fn open(&mut self, key: Key) {
        self.open = Some(key);
    }
    /// Back to the overview; false when it is already shown.
    pub fn back(&mut self) -> bool {
        self.open.take().is_some()
    }
    pub fn current(&self) -> Option<&Key> {
        self.open.as_ref()
    }
    /// After a new snapshot: the open group's index, or back to the overview when the group
    /// is gone.
    pub fn sync(&mut self, overview: &Overview) -> Option<usize> {
        let found = self.open.as_ref().and_then(|key| overview.find(key));
        if found.is_none() {
            self.open = None;
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use uuid::Uuid;

    fn config(rename: bool) -> Config {
        Config {
            input: "C:/in".into(),
            output: "C:/out".into(),
            handbrake: "".into(),
            sevenzip: "".into(),
            vault: "".into(),
            preset: "".into(),
            convert: true,
            quality: 85,
            resolution: [2000, 2000],
            auto_extract: true,
            reorganize: false,
            rename,
            keep_modified_time: false,
            sound: SoundSettings::default(),
            shutdown: ShutdownSettings::default(),
            parallel: Parallel::default(),
        }
    }
    fn job(output: &str, kind: Kind, state: JobState) -> Job {
        Job {
            id: Uuid::new_v4(),
            input: PathBuf::from("C:/in").join(output),
            output: PathBuf::from("C:/out").join(output),
            staging: "C:/temp/x".into(),
            kind,
            state,
            source_size: 1,
            source_modified: 1,
            step: Step::Convert,
            creation_time: None,
            creation_tag: None,
            archive: None,
            failure: None,
            volumes: Vec::new(),
            attempts: 0,
            output_size: None,
        }
    }
    fn session(jobs: Vec<Job>, rename: bool) -> Session {
        Session {
            version: 2,
            id: Uuid::new_v4(),
            config: config(rename),
            state: BatchState::Running,
            jobs,
            completion_notified: false,
            folders: Vec::new(),
            skipped: Vec::new(),
            extracting: false,
            archive_setup: None,
        }
    }
    fn archive(folder: &str, state: JobState) -> Job {
        let mut job = job(folder, Kind::Archive, state);
        job.input = PathBuf::from(format!("C:/in/{folder}.zip"));
        job.staging = PathBuf::from(format!("C:/temp/extracted/{folder}"));
        job
    }
    /// A file extracted from `archive` into its folder.
    fn extracted(archive: &Job, name: &str, state: JobState) -> Job {
        let folder = filename(&archive.output);
        let mut job = job(&format!("{folder}/{name}"), Kind::Image, state);
        job.input = archive.staging.join(name);
        job.archive = Some(archive.id);
        job
    }
    fn filename(path: &Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
    }
    fn names(o: &Overview, filter: Filter) -> Vec<&str> {
        o.groups
            .iter()
            .filter(|g| g.visible(filter))
            .map(|g| g.name.as_str())
            .collect()
    }
    use JobState::*;

    #[test]
    fn jobs_group_by_first_level_parent_in_natural_order_with_root_files_last() {
        let photos = archive("photos", Completed);
        let jobs = vec![
            photos.clone(),
            job("Album 10/a.jpg", Kind::Image, Completed),
            job("Album 2/b.jpg", Kind::Image, Pending),
            job("Album 2/deep/c.mp4", Kind::Video, Pending),
            job("loose.jpg", Kind::Image, Pending),
            job("女巫/d.jpg", Kind::Image, Pending),
            extracted(&photos, "p1.jpg", Completed),
            extracted(&photos, "p2.jpg", Staged),
        ];
        let s = session(jobs, false);
        let o = Overview::new(&s);
        assert_eq!(
            names(&o, Filter::All),
            ["Album 2", "Album 10", "photos", "女巫", "Root files"]
        );
        let album2 = &o.groups[0];
        assert_eq!(
            (album2.kind, album2.jobs.as_slice()),
            (GroupKind::Folder, &[2, 3][..])
        );
        let photos = &o.groups[2];
        // The archive and its files are one group, the archive first.
        assert_eq!(photos.kind, GroupKind::Archive);
        assert_eq!(
            (photos.archive, photos.jobs.as_slice()),
            (Some(0), &[0, 6, 7][..])
        );
        let counts = photos.counts(Filter::All);
        assert_eq!((counts.total, counts.done(), counts.staged), (2, 2, 1));
        assert_eq!(
            photos.status(&s, Filter::All),
            Status::Converted { copied: false }
        );
        let root = &o.groups[4];
        assert_eq!(
            (root.kind, root.jobs.as_slice()),
            (GroupKind::Root, &[4][..])
        );
        assert_eq!(o.of_job, [2, 1, 0, 0, 4, 3, 2, 2]);
        assert_eq!(
            [Filter::All, Filter::Images, Filter::Videos, Filter::Failed].map(|f| o.total(f)),
            [8, 6, 1, 0]
        );
    }

    #[test]
    fn group_status_follows_its_jobs_and_the_batch() {
        let mut s = session(
            vec![
                job("A/1.jpg", Kind::Image, Completed),
                job("A/2.jpg", Kind::Image, Running),
                job("A/3.jpg", Kind::Image, Pending),
                job("B/1.jpg", Kind::Image, Pending),
                job("C/1.jpg", Kind::Image, Completed),
                job("D/1.jpg", Kind::Image, Completed),
                job("D/2.jpg", Kind::Image, Failed("bad".into())),
            ],
            false,
        );
        let status = |s: &Session| {
            let o = Overview::new(s);
            o.groups
                .iter()
                .map(|g| g.status(s, Filter::All))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            status(&s),
            [
                Status::Converting,
                Status::Pending,
                Status::Done,
                Status::NeedsAttention
            ]
        );
        let o = Overview::new(&s);
        assert_eq!(o.running, [(1, 0)]);
        assert_eq!(o.groups[3].counts(Filter::All).failed, 1);
        // Paused: a started group says so, an untouched one is still pending.
        s.jobs[1].state = Staged;
        s.state = BatchState::Paused;
        assert_eq!(&status(&s)[..2], [Status::Paused, Status::Pending]);
        // Copies say Copying.
        s.config.convert = false;
        s.jobs[2].kind = Kind::Copy;
        s.jobs[2].state = Running;
        s.state = BatchState::Running;
        assert_eq!(status(&s)[0], Status::Copying);
    }

    #[test]
    fn standalone_extraction_groups_archives_by_their_distinct_input_destinations() {
        let mut finished = archive("Album 2", Completed);
        finished.output = PathBuf::from("C:/in/Album 2");
        let mut active = archive("Album 2", Running);
        active.input = PathBuf::from("C:/in/nested/Album 2.rar");
        active.output = PathBuf::from("C:/in/nested/Album 2");
        let mut failed = archive("Album 10", Failed("broken".into()));
        failed.output = PathBuf::from("C:/in/Album 10");
        let mut s = session(vec![finished, active, failed], false);
        s.extracting = true;
        s.archive_setup = Some(ArchiveSetup {
            archived_originals: "C:/archived-originals".into(),
            start_after_extract: false,
        });

        let o = Overview::new(&s);
        assert_eq!(
            names(&o, Filter::All),
            ["Album 2", "Album 10", "nested/Album 2"]
        );
        assert_eq!(names(&o, Filter::Failed), ["Album 10"]);
        assert_eq!(o.running, [(1, 2)]);
        assert_eq!(o.groups[0].status(&s, Filter::All), Status::Extracted);
        assert_eq!(o.groups[2].status(&s, Filter::All), Status::Extracting);
        assert_eq!(o.groups[2].jobs, [1]);
        assert_eq!(o.groups[2].preview, "→ C:/in/nested/Album 2");
    }

    #[test]
    fn an_archive_group_shows_its_extraction_or_failure_then_its_files() {
        let a = archive("相册", Pending);
        let mut s = session(
            vec![a.clone(), job("loose.jpg", Kind::Image, Pending)],
            true,
        );
        s.extracting = true;
        let o = Overview::new(&s);
        assert_eq!(names(&o, Filter::All), ["相册", "Root files"]);
        assert_eq!(o.groups[0].status(&s, Filter::All), Status::Pending);
        assert_eq!(o.groups[0].counts(Filter::All).total, 0);
        s.jobs[0].state = Running;
        let o = Overview::new(&s);
        assert_eq!(o.groups[0].status(&s, Filter::All), Status::Extracting);
        assert_eq!(o.running, [(0, 0)]);
        // Extracted while other archives still extract: its files are not planned yet.
        s.jobs[0].state = Completed;
        let o = Overview::new(&s);
        assert_eq!(o.groups[0].status(&s, Filter::All), Status::Extracted);
        s.extracting = false;
        assert_eq!(o.groups[0].status(&s, Filter::All), Status::Done);
        s.extracting = true;
        // A failed archive shows its class and counts as one failure.
        s.jobs[0].state = Failed("encrypted".into());
        s.jobs[0].failure = Some(ArchiveFailure::PasswordRequired);
        let o = Overview::new(&s);
        let group = &o.groups[0];
        assert_eq!(
            group.status(&s, Filter::All),
            Status::ArchiveFailed(ArchiveFailure::PasswordRequired)
        );
        assert_eq!(group.counts(Filter::All).failed, 1);
        assert_eq!(group.counts(Filter::All).total, 0);
        // Failed lists it; Images, with no file of it yet, does not.
        assert_eq!(names(&o, Filter::Failed), ["相册"]);
        assert_eq!(names(&o, Filter::Images), ["Root files"]);
        // Retry after Start: the archive extracts and its files are appended at the end of
        // the session; the existing row gains them.
        s.extracting = false;
        s.jobs[0].state = Completed;
        s.jobs[0].failure = None;
        s.jobs.push(extracted(&a, "1.jpg", Pending));
        s.jobs.push(extracted(&a, "2.jpg", Pending));
        let o = Overview::new(&s);
        assert_eq!(names(&o, Filter::All), ["相册", "Root files"]);
        assert_eq!(o.groups[0].jobs, [0, 2, 3]);
        assert_eq!(o.groups[0].counts(Filter::All).total, 2);
        assert_eq!(o.groups[0].status(&s, Filter::All), Status::Pending);
        assert_eq!(o.groups[0].preview, "→ 相册 1..2.jpg");
    }

    #[test]
    fn filters_choose_the_groups_and_what_they_count() {
        let s = session(
            vec![
                job("A/1.jpg", Kind::Image, Completed),
                job("A/2.mp4", Kind::Video, Failed("bad".into())),
                job("B/1.jpg", Kind::Image, Pending),
                job("C/notes.txt", Kind::Copy, Completed),
                job("C/photo.png", Kind::Copy, Pending),
            ],
            false,
        );
        let o = Overview::new(&s);
        assert_eq!(names(&o, Filter::All), ["A", "B", "C"]);
        assert_eq!(names(&o, Filter::Images), ["A", "B", "C"]);
        assert_eq!(names(&o, Filter::Videos), ["A"]);
        assert_eq!(names(&o, Filter::Failed), ["A"]);
        let a = &o.groups[0];
        assert_eq!(a.counts(Filter::Images).total, 1);
        assert_eq!(a.status(&s, Filter::Images), Status::Done);
        assert_eq!(a.status(&s, Filter::All), Status::NeedsAttention);
        assert_eq!(a.counts(Filter::Failed).failed, 1);
        assert_eq!(a.filtered(&s, Filter::Videos).collect::<Vec<_>>(), [1]);
        // A copied PNG counts as an image, a text file under All files only.
        assert_eq!(o.groups[2].counts(Filter::Images).total, 1);
        assert_eq!(o.groups[2].filtered(&s, Filter::All).count(), 2);
        assert_eq!(media(&s.jobs[3]), None);
    }

    #[test]
    fn the_preview_names_the_renamed_range_or_the_destination_folder() {
        let s = session(
            vec![
                job("Album A/Album A 1.jpg", Kind::Image, Pending),
                job("Album A/Album A 2.jpg", Kind::Image, Pending),
                job("Album A/Album A 3.mp4", Kind::Video, Pending),
                job("Album A/deep/x.jpg", Kind::Image, Pending),
                job("Solo/Solo 1.jpg", Kind::Image, Pending),
                job("loose.jpg", Kind::Image, Pending),
            ],
            true,
        );
        let o = Overview::new(&s);
        assert_eq!(
            o.groups[0].preview,
            "→ Album A 1..3 (.jpg, .mp4) · 1 in subfolders keep their names"
        );
        assert_eq!(o.groups[1].preview, "→ Solo 1.jpg");
        assert_eq!(
            o.groups[2].preview,
            format!("→ {}", Path::new("C:/out").display())
        );
        let s = session(vec![job("Album A/a.jpg", Kind::Image, Pending)], false);
        let o = Overview::new(&s);
        assert_eq!(
            o.groups[0].preview,
            format!("→ {}", Path::new("C:/out").join("Album A").display())
        );
        assert_eq!(display(Path::new(r"\\?\E:\out\x")), r"E:\out\x");
    }

    #[test]
    fn the_output_folder_is_the_groups_folder_below_output_or_output_itself() {
        let photos = archive("photos", Failed("broken".into()));
        let s = session(
            vec![
                photos,
                job("Album/deep/a.jpg", Kind::Image, Pending),
                job("loose.jpg", Kind::Image, Pending),
            ],
            false,
        );
        let o = Overview::new(&s);
        let folders: Vec<_> = o.groups.iter().map(|g| g.output_folder(&s)).collect();
        let out = Path::new("C:/out");
        assert_eq!(
            folders,
            [out.join("Album"), out.join("photos"), out.to_path_buf()]
        );
        // A standalone extraction's target folder is in Input.
        let mut failed = archive("Album 10", Failed("broken".into()));
        failed.output = PathBuf::from("C:/in/nested/Album 10");
        let mut s = session(vec![failed], false);
        s.archive_setup = Some(ArchiveSetup {
            archived_originals: "C:/archived-originals".into(),
            start_after_extract: false,
        });
        let o = Overview::new(&s);
        assert_eq!(
            o.groups[0].output_folder(&s),
            Path::new("C:/in/nested/Album 10")
        );
    }

    #[test]
    fn the_active_group_and_its_chip_hold_between_two_files() {
        let mut s = session(
            vec![
                job("A/1.jpg", Kind::Image, Running),
                job("A/2.jpg", Kind::Image, Pending),
                job("B/1.jpg", Kind::Image, Pending),
                job("B/2.mp4", Kind::Video, Pending),
            ],
            false,
        );
        let mut activity = Activity::default();
        let mut snapshot = |s: &Session| {
            let o = Overview::new(s);
            activity.sync(s, &o);
            let status: Vec<Status> = o
                .groups
                .iter()
                .enumerate()
                .map(|(i, g)| activity.status(i, g, s, Filter::All))
                .collect();
            let current = activity.current().map(|c| (c.index, c.running));
            (activity.group(), status, current, activity.clone(), o)
        };
        let (group, status, current, ..) = snapshot(&s);
        assert_eq!(group, Some(0));
        assert_eq!(status, [Status::Converting, Status::Pending]);
        assert_eq!(current, Some((0, true)));
        // A/1 is converted and A/2 has not started yet: the snapshot says nothing runs.
        s.jobs[0].state = Staged;
        let (group, status, current, activity, o) = snapshot(&s);
        assert_eq!(o.groups[0].status(&s, Filter::All), Status::Pending);
        assert_eq!(group, Some(0));
        assert_eq!(status, [Status::Converting, Status::Pending]);
        // The last file stays the current one, as no longer running.
        assert_eq!(current, Some((0, false)));
        // Images keep the chip for an image; Videos and Failed never borrow it.
        assert_eq!(
            activity.status(0, &o.groups[0], &s, Filter::Images),
            Status::Converting
        );
        assert_eq!(
            activity.status(1, &o.groups[1], &s, Filter::Images),
            Status::Pending
        );
        assert_eq!(
            activity.status(0, &o.groups[0], &s, Filter::Videos),
            o.groups[0].status(&s, Filter::Videos)
        );
        assert_eq!(
            activity.status(0, &o.groups[0], &s, Filter::Failed),
            o.groups[0].status(&s, Filter::Failed)
        );
        // The next file of the same group starts.
        s.jobs[1].state = Running;
        let (group, status, current, ..) = snapshot(&s);
        assert_eq!((group, current), (Some(0), Some((1, true))));
        assert_eq!(status, [Status::Converting, Status::Pending]);
        // A's last file is done: nothing is left in A, so it is no longer active, while
        // "Now converting" keeps naming its file until B starts.
        s.jobs[1].state = Staged;
        let (group, status, current, ..) = snapshot(&s);
        assert_eq!((group, current), (None, Some((1, false))));
        assert_eq!(
            status,
            [Status::Converted { copied: false }, Status::Pending]
        );
        // A job in another group starts: it becomes the active one.
        s.jobs[2].state = Running;
        let (group, status, current, ..) = snapshot(&s);
        assert_eq!((group, current), (Some(1), Some((2, true))));
        assert_eq!(
            status,
            [Status::Converted { copied: false }, Status::Converting]
        );
        // A copy keeps Copying.
        s.config.convert = false;
        s.jobs[2].kind = Kind::Copy;
        snapshot(&s);
        s.jobs[2].state = Staged;
        let (group, status, ..) = snapshot(&s);
        assert_eq!(group, Some(1));
        assert_eq!(status[1], Status::Copying);
    }

    #[test]
    fn several_files_in_flight_make_every_group_active_and_the_last_started_current() {
        let mut s = session(
            vec![
                job("A/1.jpg", Kind::Image, Running),
                job("A/2.jpg", Kind::Image, Running),
                job("B/1.jpg", Kind::Image, Running),
                job("B/2.jpg", Kind::Image, Pending),
                job("C/1.jpg", Kind::Image, Pending),
            ],
            false,
        );
        let mut activity = Activity::default();
        let o = Overview::new(&s);
        assert_eq!(o.running, [(0, 0), (1, 0), (2, 1)]);
        assert_eq!(o.groups[0].counts(Filter::All).in_flight, 2);
        activity.sync(&s, &o);
        assert_eq!(activity.running(), 3);
        assert!(activity.is_active(0) && activity.is_active(1) && !activity.is_active(2));
        // The last one in queue order started last.
        assert_eq!(activity.current().map(|c| c.index), Some(2));
        assert_eq!(activity.group(), Some(1));
        // A/1 is done and B/2 starts: B/2 is the latest start.
        s.jobs[0].state = Staged;
        s.jobs[3].state = Running;
        activity.sync(&s, &Overview::new(&s));
        assert_eq!(activity.current().map(|c| c.index), Some(3));
        // B/1 is done, nothing new starts: B/2 stays current while it runs.
        s.jobs[2].state = Staged;
        activity.sync(&s, &Overview::new(&s));
        assert_eq!(
            activity.current().map(|c| (c.index, c.running)),
            Some((3, true))
        );
        assert!(activity.is_active(0) && activity.is_active(1));
        // A gap with nothing running: B/2 stays named, but no group is active, as neither A
        // nor B has a pending file left.
        s.jobs[1].state = Staged;
        s.jobs[3].state = Staged;
        let o = Overview::new(&s);
        activity.sync(&s, &o);
        assert_eq!(
            activity.current().map(|c| (c.index, c.running)),
            Some((3, false))
        );
        assert_eq!(activity.running(), 0);
        assert!(!activity.is_active(0) && !activity.is_active(1));
        // C/1 starts.
        s.jobs[4].state = Running;
        activity.sync(&s, &Overview::new(&s));
        assert_eq!(activity.current().map(|c| c.index), Some(4));
        assert!(activity.is_active(2));
    }
    #[test]
    fn the_activity_ends_when_the_batch_rests_or_nothing_is_left() {
        let running = || {
            session(
                vec![
                    job("A/1.jpg", Kind::Image, Running),
                    job("A/2.jpg", Kind::Image, Pending),
                ],
                false,
            )
        };
        for state in [
            BatchState::Paused,
            BatchState::Finished,
            BatchState::Stopped,
        ] {
            let mut s = running();
            let mut activity = Activity::default();
            activity.sync(&s, &Overview::new(&s));
            assert_eq!(activity.group(), Some(0));
            // The engine reports the pause (finish, stop) with nothing running.
            s.jobs[0].state = Staged;
            s.state = state;
            let o = Overview::new(&s);
            activity.sync(&s, &o);
            assert_eq!((activity.group(), activity.current()), (None, None));
            assert_eq!(
                activity.status(0, &o.groups[0], &s, Filter::All),
                o.groups[0].status(&s, Filter::All)
            );
        }
        // Pausing still runs the current file.
        let mut s = running();
        s.state = BatchState::Pausing;
        let mut activity = Activity::default();
        activity.sync(&s, &Overview::new(&s));
        assert_eq!(activity.group(), Some(0));
        // Running with nothing pending: the finalization comes next, nothing is current.
        let mut s = running();
        activity.sync(&s, &Overview::new(&s));
        s.jobs[0].state = Staged;
        s.jobs[1].state = Failed("bad".into());
        activity.sync(&s, &Overview::new(&s));
        assert_eq!(activity.current(), None);
        // A gap with no file run before it (right after Start) shows nothing either.
        let mut s = running();
        s.jobs[0].state = Pending;
        let mut activity = Activity::default();
        activity.sync(&s, &Overview::new(&s));
        assert_eq!(activity.current(), None);
    }

    #[test]
    fn navigation_opens_a_group_goes_back_and_survives_snapshots() {
        let mut s = session(
            vec![
                job("A/1.jpg", Kind::Image, Pending),
                job("B/1.jpg", Kind::Image, Pending),
            ],
            false,
        );
        let mut nav = Navigation::default();
        assert_eq!(nav.sync(&Overview::new(&s)), None);
        assert!(!nav.back()); // Already the overview: Esc does nothing.
        nav.open(Key::Folder("B".into()));
        assert_eq!(nav.sync(&Overview::new(&s)), Some(1));
        // A group sorted before it appears: the same group stays open at its new index.
        s.jobs.push(job("0 first/1.jpg", Kind::Image, Pending));
        assert_eq!(nav.sync(&Overview::new(&s)), Some(2));
        assert_eq!(nav.current(), Some(&Key::Folder("B".into())));
        // Breadcrumb, Esc or mouse back.
        assert!(nav.back());
        assert_eq!(nav.current(), None);
        // The open group disappears (Edit setup, a new scan): back to the overview.
        nav.open(Key::Folder("B".into()));
        s.jobs.remove(1);
        assert_eq!(nav.sync(&Overview::new(&s)), None);
        assert_eq!(nav.current(), None);
        nav.open(Key::Root);
        assert_eq!(nav.sync(&Overview::new(&s)), None);
    }
}
