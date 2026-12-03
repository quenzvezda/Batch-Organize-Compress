use crate::{
    archive::{self, Archiver, Failure},
    contents::{self, ArchiveContents},
    diagnostics::Log,
    metadata::{self, Media, Problem},
    model::*,
    mover::{self, Mover},
    parallel, paths, planner,
    power::{self, Abort, PendingShutdown, Power},
    session, sound,
    tools::{self, Tool},
    vault,
    worker::{Conversion, Wake},
    workspace,
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

pub enum Command {
    Plan(Config),
    ScanInput(PathBuf),
    /// Move the files a converting batch leaves out to Archived originals: with `from_queue`
    /// those the loaded queue left out (`Session::skipped`, in its Input), else those a new
    /// scan of `input` finds (`Inventory::others`), which is scanned again afterwards. Not
    /// while a job runs: only without a queue or with one that is Ready, Finished or Stopped
    /// (the files are no jobs, so the plan does not change). The files move on a thread of
    /// the engine's (`mover::Mover`): the command returns once the move has started,
    /// `Event::MoveProgress` reports it, `Event::MoveFinished` ends it.
    ArchiveOthers {
        input: PathBuf,
        archived: PathBuf,
        from_queue: bool,
    },
    /// Move no further file of the running `ArchiveOthers` or `MoveIntoInput`. The file in
    /// progress is finished; the others stay where they are and are reported as kept
    /// (`mover::STOPPED`).
    StopMove,
    /// Count what moving the files and folders dropped on the window into `input` would do
    /// (`input::inspect_drop`), on a thread of its own since a folder may hold tens of
    /// thousands of files; answered by `Event::DropInspected`. Accepted when `MoveIntoInput`
    /// is, and only for an existing Input folder.
    InspectDrop {
        items: Vec<PathBuf>,
        input: PathBuf,
    },
    /// Move the dropped `items` that `Event::DropInspected` with `request_id` counted into
    /// `input`, on the mover's thread as `ArchiveOthers` does (`Event::MoveProgress`,
    /// `StopMove`, `Event::MoveFinished`), then scan Input again. Only with no queue open
    /// (none, or Finished or Stopped, with no job in flight), so a queue's source never
    /// changes under it.
    MoveIntoInput {
        request_id: uuid::Uuid,
        items: Vec<PathBuf>,
        input: PathBuf,
    },
    /// List what these archives hold without extracting them (`contents`): the first volume
    /// of each set, one archive at a time on a thread of the engine's, with the password
    /// attempts of extraction (`sevenzip` and the `vault` of the setup). Answered by
    /// `Event::ArchiveListing` while one is listed and `Event::ArchiveListed` for each; one
    /// listed before and unchanged since (path, size, modified time) is answered from the
    /// cache at once. Refused while a queue is open or files move. Not counted by
    /// `Event::Handled`, so the GUI does not wait for it.
    ListArchives {
        archives: Vec<PathBuf>,
        sevenzip: PathBuf,
        vault: PathBuf,
    },
    /// Stop the running listing (7-Zip is killed) and drop the archives waiting for theirs;
    /// each is answered as `ArchiveFailure::Stopped`. Not counted by `Event::Handled`.
    StopListing,
    ExtractArchives {
        config: Config,
        setup: ArchiveSetup,
    },
    StartBatch(Config),
    ConfirmPlan {
        request_id: uuid::Uuid,
        accepted: bool,
    },
    /// The answer to `Event::ToolsRequired`.
    AnswerTools {
        request_id: uuid::Uuid,
        answer: ToolAnswer,
    },
    /// Use these tools for the loaded batch from now on (setup installed or located one).
    /// Allowed in every state: a running job keeps its process, the next one uses the new
    /// path, so Retry failed runs with it. Without a batch it changes nothing.
    SetTools {
        handbrake: PathBuf,
        sevenzip: PathBuf,
    },
    Start(Session),
    TestSound(SoundSettings),
    Pause,
    Resume,
    StopAndRequeue,
    RetryFailed,
    /// Retry failed for some jobs only (one group of the queue view): the failed jobs among
    /// these IDs are queued again and every other failed job stays failed. It never plans the
    /// queue anew, which would reset the other groups too.
    RetryFailedJobs(Vec<uuid::Uuid>),
    CloseQueue,
    /// Change the loaded batch's shutdown setting. Allowed in every state; it only affects
    /// a finish that has not happened yet and never reschedules a pending shutdown.
    SetShutdown(ShutdownSettings),
    /// Change the loaded batch's Parallel images setting. Allowed in every state: running
    /// jobs go on, and the next dispatch respects the new limit.
    SetParallel(Parallel),
    /// Abort the system shutdown scheduled after the batch finished.
    CancelShutdown,
    /// Stop the engine thread (application close). Never shuts down the computer.
    Shutdown,
    /// Write one GUI-side record, such as the fonts loaded at startup, to the diagnostic log.
    /// Changes no state and is not itself logged as a command.
    Log {
        level: &'static str,
        event: &'static str,
        data: serde_json::Value,
    },
    /// Internal: a copy or image worker thread ended or an image header was read, so the
    /// engine collects it now instead of at its next poll. At most one is queued at a time
    /// (see `Engine::with_archiver`). Changes no state and is not logged.
    #[doc(hidden)]
    Wake,
}
impl Command {
    fn name(&self) -> &'static str {
        match self {
            Self::Plan(_) => "plan",
            Self::ScanInput(_) => "scan_input",
            Self::ArchiveOthers { .. } => "archive_others",
            Self::StopMove => "stop_move",
            Self::InspectDrop { .. } => "inspect_drop",
            Self::MoveIntoInput { .. } => "move_into_input",
            Self::ListArchives { .. } => "list_archives",
            Self::StopListing => "stop_listing",
            Self::ExtractArchives { .. } => "extract_archives",
            Self::StartBatch(_) => "start_batch",
            Self::ConfirmPlan { .. } => "confirm_plan",
            Self::AnswerTools { .. } => "answer_tools",
            Self::SetTools { .. } => "set_tools",
            Self::Start(_) => "restore",
            Self::TestSound(_) => "test_sound",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::StopAndRequeue => "stop_requeue",
            Self::RetryFailed | Self::RetryFailedJobs(_) => "retry_failed",
            Self::CloseQueue => "close_queue",
            Self::SetShutdown(_) => "set_shutdown",
            Self::SetParallel(_) => "set_parallel",
            Self::CancelShutdown => "cancel_shutdown",
            Self::Shutdown => "shutdown",
            Self::Log { .. } => "log",
            Self::Wake => "wake",
        }
    }
}
pub enum Event {
    InputScanned {
        inventory: crate::input::Inventory,
        prompt: bool,
    },
    ConfirmationRequired {
        request_id: uuid::Uuid,
        title: String,
        message: String,
    },
    /// The scan needs a tool that does not work (`needs`). Nothing is created until the GUI
    /// answers with `Command::AnswerTools`.
    ToolsRequired {
        request_id: uuid::Uuid,
        needs: Vec<ToolNeed>,
    },
    PlanCancelled,
    Notice(String),
    /// Boxed: a session is much larger than every other event.
    Snapshot(Box<Session>),
    /// Live encode progress for a running video job, the copied share of a copy job, or the
    /// extracted share of an archive. Sent only when it changes and never checkpointed.
    Progress {
        job: uuid::Uuid,
        progress: VideoProgress,
    },
    /// A shutdown Batch Mover scheduled: once per finished batch cycle, or restored from the
    /// shutdown record at startup. A restored one may have been cancelled outside the app.
    ShutdownScheduled {
        pending: PendingShutdown,
        restored: bool,
    },
    ShutdownCancelled,
    /// `shutdown /a` reported that nothing was pending (exit code 1116).
    ShutdownNotPending,
    /// The abort was not confirmed, so the shutdown may still happen.
    ShutdownCancelFailed(String),
    /// The parallel limit for image and copy jobs: at the start of a run, when Auto changes
    /// it and when the setting changes during a run. `auto` is false for a fixed number.
    Parallel {
        limit: usize,
        auto: bool,
    },
    /// How far the move of `Command::ArchiveOthers` or `MoveIntoInput` (`into_input`) has
    /// come: files handled (moved or kept) of `total`, their bytes plus the copied part of the
    /// current file, and the file being moved, relative to Input (a dropped one by its full
    /// path). Sent when the move starts and whenever this changes.
    MoveProgress {
        done: usize,
        total: usize,
        bytes_done: u64,
        bytes_total: u64,
        current: PathBuf,
        into_input: bool,
    },
    /// What moving dropped items into Input would do (`Command::InspectDrop`): the files,
    /// their bytes and the folders that would move, whether across drives, and the items
    /// skipped because Input holds their name (`collisions`) or with why (`rejected`).
    DropInspected {
        request_id: uuid::Uuid,
        files: usize,
        bytes: u64,
        folders: usize,
        cross_volume: bool,
        collisions: Vec<PathBuf>,
        rejected: Vec<(PathBuf, String)>,
    },
    /// The move has ended: `moved` files are in Archived originals (or Input), `kept` stayed
    /// where they were (a target that exists, a file that changed, a dropped item that cannot
    /// move, or not attempted after `StopMove`). The notice and the new scan of Input follow.
    MoveFinished {
        moved: usize,
        kept: usize,
        stopped: bool,
    },
    /// The archive being listed (`Command::ListArchives`): its attempt, 1 for the first, of
    /// `total` (none, then each vault password), and the archives waiting behind it. Sent
    /// when a listing starts and whenever this changes.
    ArchiveListing {
        archive: PathBuf,
        attempt: usize,
        total: usize,
        queued: usize,
    },
    /// What an archive holds, or why it was not listed: `Stopped` when the listing was
    /// stopped or refused before it ran, `Other` with `contents::INNER_TAR` for a compressed
    /// tar. Also sent after each scan for the archives whose cached result is still valid.
    ArchiveListed {
        archive: PathBuf,
        result: std::result::Result<Arc<ArchiveContents>, Failure>,
    },
    /// The engine has handled this many commands (every command but `Log`, `Wake`,
    /// `ListArchives` and `StopListing`), in
    /// the order they were sent, whether they succeeded or not. Sent after the command's
    /// snapshot or error, so the GUI knows its click was answered.
    Handled(u64),
    Error(String),
    Closed,
}

/// A tool the scan needs that did not pass its check.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ToolNeed {
    pub tool: Tool,
    /// The videos or root archives that need it.
    pub files: usize,
    /// The path that was checked.
    pub path: PathBuf,
    pub error: String,
}

/// How the user answered `Event::ToolsRequired`.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolAnswer {
    /// Scan again with these tool paths (after Download or Locate…). Asks again when one
    /// still fails.
    Retry {
        handbrake: PathBuf,
        sevenzip: PathBuf,
    },
    /// Plan the batch; the files that need a missing tool are planned as Failed
    /// (`HANDBRAKE_NOT_SET_UP`, `SEVENZIP_NOT_SET_UP`), so Retry failed takes them once the
    /// tool is set up.
    Continue,
    Cancel,
}

/// The failure of a video planned or started without a working HandBrakeCLI.
pub const HANDBRAKE_NOT_SET_UP: &str =
    "HandBrakeCLI is not set up. Set it up with Set up tools under Advanced, then Retry failed.";
/// The failure of a root archive planned without a working 7-Zip (`ArchiveFailure::ToolMissing`).
pub const SEVENZIP_NOT_SET_UP: &str =
    "7-Zip is not set up. Set it up with Set up tools under Advanced, then Retry failed.";

/// A command and when it was sent, so the engine logs how long it waited in the queue.
pub struct Envelope {
    command: Command,
    sent: Instant,
}

/// The sending side of the engine's command queue. Each command carries its send time.
#[derive(Clone)]
pub struct Commands(Sender<Envelope>);
impl Commands {
    pub fn send(&self, command: Command) -> std::result::Result<(), Stopped> {
        self.0
            .send(Envelope {
                command,
                sent: Instant::now(),
            })
            .map_err(|_| Stopped)
    }
}

/// The engine thread has ended, so a command could not be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped;
impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The conversion engine has stopped.")
    }
}
impl std::error::Error for Stopped {}

pub struct Engine {
    pub commands: Commands,
    pub events: Receiver<Event>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Engine {
    pub fn spawn(checkpoint: PathBuf) -> Self {
        Self::with_power(checkpoint, Box::new(crate::power::System))
    }
    /// Spawn with an injected shutdown backend; tests pass a recorder instead of the real command.
    pub fn with_power(checkpoint: PathBuf, power: Box<dyn Power>) -> Self {
        Self::with_backends(checkpoint, power, Box::new(metadata::Builtin))
    }
    /// Spawn with injected shutdown and video metadata backends.
    pub fn with_backends(
        checkpoint: PathBuf,
        power: Box<dyn Power>,
        media: Box<dyn Media>,
    ) -> Self {
        Self::with_archiver(checkpoint, power, media, Box::new(archive::SevenZip))
    }
    /// Spawn with injected shutdown, video metadata and 7-Zip backends.
    pub fn with_archiver(
        checkpoint: PathBuf,
        power: Box<dyn Power>,
        media: Box<dyn Media>,
        archiver: Box<dyn Archiver>,
    ) -> Self {
        Self::with_tools(checkpoint, power, media, archiver, check_handbrake)
    }
    /// Spawn with every backend injected, including the scan-time HandBrakeCLI check (it
    /// returns the version the tool reports).
    pub fn with_tools(
        checkpoint: PathBuf,
        power: Box<dyn Power>,
        media: Box<dyn Media>,
        archiver: Box<dyn Archiver>,
        handbrake: fn(&Path) -> Result<String>,
    ) -> Self {
        let (commands, receive) = mpsc::channel();
        let commands = Commands(commands);
        let (send, events) = mpsc::channel();
        let woken = Arc::new(AtomicBool::new(false));
        let wake = coalesced_wake(commands.clone(), woken.clone());
        let thread = thread::spawn(move || {
            Actor {
                checkpoint,
                receive,
                send,
                session: None,
                active: Vec::new(),
                progress: HashMap::new(),
                reserved: HashMap::new(),
                prober: Prober::spawn(Some(wake.clone())),
                wake: Some(wake),
                woken,
                inbox: VecDeque::new(),
                handled: 0,
                checkpoints: RefCell::default(),
                unlink: RefCell::default(),
                save_interval: SAVE_INTERVAL,
                snapshot_interval: SNAPSHOT_INTERVAL,
                finalize_slice: FINALIZE_SLICE,
                snapshot: Default::default(),
                snapshot_due: Default::default(),
                urgent: Default::default(),
                sampler: Box::new(parallel::System::default()),
                sampled: None,
                load: None,
                controller: parallel::Controller::new(
                    parallel::cores(),
                    parallel::auto_max(parallel::cores()),
                ),
                cores: parallel::cores(),
                dispatching: false,
                memory_wait: false,
                peak: 0,
                again: false,
                log: None,
                pending_plan: None,
                pending_tools: None,
                handbrake_check: handbrake,
                handbrake_checked: HashMap::new(),
                audio: None,
                audio_reports: None,
                power,
                media,
                archiver,
                started: None,
                stall: None,
                stall_timeout: archive::STALL_TIMEOUT,
                shutdown: None,
                extraction: None,
                remembered: HashMap::new(),
                moving: None,
                dropping: None,
                listing: Listings::default(),
                waited: None,
                stats: LoopStats::default(),
            }
            .run()
        });
        Self {
            commands,
            events,
            thread: Some(thread),
        }
    }
}

/// The wake-up given to workers and the prober: one `Command::Wake` in the queue at a time,
/// however many of them end. The loop clears `woken` before it collects (`tick`), so a job
/// that ends after that queues the next one. Before, every ending job queued a Wake of its
/// own and the loop took one message per tick: with several jobs started per tick the queue
/// grew without end, and a Pause waited behind it (36 s in a measured batch).
fn coalesced_wake(commands: Commands, woken: Arc<AtomicBool>) -> Wake {
    Arc::new(move || {
        if !woken.swap(true, Ordering::AcqRel) {
            let _ = commands.send(Command::Wake);
        }
    })
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// During steady progress the checkpoint is written at most this often; state transitions
/// are written at once (`Actor::save` versus `Actor::save_later`).
const SAVE_INTERVAL: Duration = Duration::from_secs(1);
/// During steady progress snapshots reach the GUI at most this often (its repaint interval).
const SNAPSHOT_INTERVAL: Duration = Duration::from_millis(100);
/// Load samples for the parallel limit are taken this often.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
/// Finalization publishes files for at most this long per tick, then handles commands.
const FINALIZE_SLICE: Duration = Duration::from_millis(100);

/// Checkpoint writes since the engine started, for `checkpoint_stats`.
#[derive(Default)]
struct Checkpoints {
    last: Option<Instant>,
    /// A change waits for the next write.
    due: bool,
    saves: u64,
    /// Requests that did not write at once but with a later write.
    coalesced: u64,
    total: Duration,
    max: Duration,
    bytes: u64,
}

/// How the engine loop kept up during a run, logged as `loop_stats` when the batch stops
/// being active (Paused, Finished, Stopped).
#[derive(Default)]
struct LoopStats {
    ticks: u64,
    tick_total: Duration,
    tick_max: Duration,
    /// The longest of each part of a tick: the throttled checkpoint and load sample,
    /// collecting ended jobs, and dispatch or finalization.
    save_max: Duration,
    collect_max: Duration,
    dispatch_max: Duration,
    /// Commands handled and the longest a command waited in the queue.
    commands: u64,
    wait_max: Duration,
    /// Wake messages received from workers.
    wakes: u64,
    /// Job starts (on the engine thread) and their total and longest time.
    starts: u64,
    start_total: Duration,
    start_max: Duration,
    /// Dispatches that stopped because the next image's header was not read yet.
    estimate_waits: u64,
    /// Dispatches and finalization slices cut short for a command that arrived meanwhile.
    yielded: u64,
    /// The state at the previous tick, to notice the end of a run.
    state: Option<BatchState>,
}
impl LoopStats {
    fn tick(&mut self, took: Duration) {
        self.ticks += 1;
        self.tick_total += took;
        self.tick_max = self.tick_max.max(took);
    }
    fn data(&self, probes: &Probed) -> serde_json::Value {
        let ms = |d: Duration| (d.as_secs_f64() * 10000.0).round() / 10.0;
        let mean = |total: Duration, n: u64| {
            if n > 0 { ms(total / n as u32) } else { 0.0 }
        };
        json!({"ticks":self.ticks,"tick_mean_ms":mean(self.tick_total,self.ticks),"tick_max_ms":ms(self.tick_max),
            "save_max_ms":ms(self.save_max),"collect_max_ms":ms(self.collect_max),"dispatch_max_ms":ms(self.dispatch_max),
            "commands":self.commands,"command_wait_max_ms":ms(self.wait_max),"wakes":self.wakes,
            "starts":self.starts,"start_mean_ms":mean(self.start_total,self.starts),"start_max_ms":ms(self.start_max),
            "estimate_waits":self.estimate_waits,"yielded":self.yielded,
            "probes":probes.count,"probe_mean_ms":mean(probes.total,probes.count),"probe_max_ms":ms(probes.max)})
    }
}

struct Actor {
    checkpoint: PathBuf,
    receive: Receiver<Envelope>,
    /// How long the command being handled waited in the queue.
    waited: Option<Duration>,
    /// Tick and command timings of the current run (`loop_stats`).
    stats: LoopStats,
    send: Sender<Event>,
    session: Option<Session>,
    /// Jobs in flight, in the order they started: any number of image and copy jobs, or a
    /// single video or archive (`exclusive`).
    active: Vec<(usize, Conversion)>,
    /// Last progress sent per job in flight, to send only changes.
    progress: HashMap<usize, VideoProgress>,
    /// Estimated memory of each image or copy job in flight (`parallel::fits`).
    reserved: HashMap<usize, u64>,
    /// Given to copy and image workers, which wake the loop when they end.
    wake: Option<Wake>,
    /// Set while a `Command::Wake` is queued; cleared by `tick` before it collects.
    woken: Arc<AtomicBool>,
    /// Commands taken from the queue and not handled yet: all of them are taken at each
    /// turn of the loop, and while dispatching or finalizing (`command_waiting`).
    inbox: VecDeque<Envelope>,
    /// Commands handled so far (`Event::Handled`).
    handled: u64,
    /// Reads image headers for the memory estimate ahead of dispatch, off this thread.
    prober: Prober,
    checkpoints: RefCell<Checkpoints>,
    /// Staging files of published jobs, removed once a checkpoint records them completed: a
    /// crash before that finds the output linked to its staging file and goes on.
    unlink: RefCell<Vec<PathBuf>>,
    save_interval: Duration,
    snapshot_interval: Duration,
    finalize_slice: Duration,
    /// When the last snapshot was sent, and whether a change waits for the next one.
    snapshot: std::cell::Cell<Option<Instant>>,
    snapshot_due: std::cell::Cell<bool>,
    /// A change for the snapshot at the end of this tick (`note`).
    urgent: std::cell::Cell<bool>,
    sampler: Box<dyn parallel::Sampler>,
    sampled: Option<Instant>,
    /// The latest load sample.
    load: Option<parallel::Load>,
    controller: parallel::Controller,
    cores: usize,
    /// Dispatching in a running batch since the last start; a new run starts the
    /// controller from the latest sample.
    dispatching: bool,
    /// A job waits for memory; logged once per wait.
    memory_wait: bool,
    /// Most jobs in flight at once in this run, for the stats.
    peak: usize,
    /// More work is ready at once (finalization was cut at its time slice).
    again: bool,
    log: Option<Log>,
    pending_plan: Option<(uuid::Uuid, Config, paths::Review, bool)>,
    /// A scan waiting for the answer to `Event::ToolsRequired`, with its approved paths.
    pending_tools: Option<(uuid::Uuid, Config, paths::Review, bool)>,
    /// Runs HandBrakeCLI `--version` at scan time (`tools::check`; tests pass a fake).
    handbrake_check: fn(&Path) -> Result<String>,
    /// HandBrakeCLI paths that passed, with the size and modified time they had, so a scan
    /// does not run the tool again for the same file.
    handbrake_checked: HashMap<PathBuf, (u64, Option<SystemTime>)>,
    audio: Option<sound::Player>,
    audio_reports: Option<Receiver<sound::Report>>,
    power: Box<dyn Power>,
    media: Box<dyn Media>,
    archiver: Box<dyn Archiver>,
    /// When the active step started, for the elapsed time of an extraction.
    started: Option<Instant>,
    /// Output length of the active extraction and since when it has not grown.
    stall: Option<(u64, Instant)>,
    /// An extraction without output for this long is stopped and fails.
    stall_timeout: Duration,
    /// Shutdown scheduled by this app and not yet cancelled or past its deadline.
    shutdown: Option<PendingShutdown>,
    /// The password attempts of the archive being extracted.
    extraction: Option<Extraction>,
    /// The password that extracted an archive, by its path, size and modified time, so an
    /// extraction of it again in this app session (after Force stop, Edit setup or a new
    /// scan) tries it first. Only in memory: never checkpointed, logged or shown, and gone
    /// after a restart.
    remembered: HashMap<Remembered, archive::Secret>,
    /// The files of `Command::ArchiveOthers` or `MoveIntoInput` being moved, polled by
    /// `collect`.
    moving: Option<Moving>,
    /// The last drop inspected (`Command::InspectDrop`), until `MoveIntoInput` takes it.
    dropping: Option<PendingDrop>,
    /// The inventory's archive listings (`Command::ListArchives`), polled by `collect`.
    listing: Listings,
}

/// The archives of `Command::ListArchives`: those waiting, the one on its thread, and the
/// results of earlier ones.
#[derive(Default)]
struct Listings {
    queue: VecDeque<PathBuf>,
    /// The archive being listed, with the size and modified time it had when it started.
    running: Option<(contents::Running, (u64, u128))>,
    /// The progress last sent: archive, attempt, attempts, archives waiting.
    sent: Option<(PathBuf, usize, usize, usize)>,
    /// 7-Zip and the vault of the latest request.
    tool: PathBuf,
    vault: PathBuf,
    /// Results by archive, with the size and modified time it had: the contents, and a
    /// damaged archive, which fails the same way until it changes. Memory only; a new scan
    /// keeps the archives that did not change.
    cache: HashMap<PathBuf, ((u64, u128), ListResult)>,
}
type ListResult = std::result::Result<Arc<ArchiveContents>, Failure>;
/// The attempts of one listing, for `archive_listed`; all zero when nothing was run.
#[derive(Default)]
struct Attempted {
    /// The attempt that ended it, of `attempts`.
    attempt: usize,
    attempts: usize,
    headers_encrypted: bool,
    /// The password that listed it is remembered for its extraction.
    remembered: bool,
}
impl Listings {
    #[cfg(test)]
    fn busy(&self) -> bool {
        self.running.is_some() || !self.queue.is_empty()
    }
    fn holds(&self, archive: &Path) -> bool {
        self.queue.iter().any(|a| a == archive)
            || self
                .running
                .as_ref()
                .is_some_and(|(r, _)| r.archive() == archive)
    }
}

/// Dropped items being inspected, then waiting for the move that the GUI confirms.
struct PendingDrop {
    request_id: uuid::Uuid,
    /// As the GUI sent them; `MoveIntoInput` must send the same.
    items: Vec<PathBuf>,
    input: PathBuf,
    inspection: Inspection,
}

enum Inspection {
    /// On its thread, which sets `finished` and wakes the engine when it ends.
    Running {
        worker: thread::JoinHandle<Result<crate::input::DropInspection>>,
        finished: Arc<AtomicBool>,
    },
    /// Sent to the GUI; logged with the move it confirms.
    Done(crate::input::DropInspection),
}

/// A running move to Archived originals and the progress last sent for it.
struct Moving {
    mover: Mover,
    sent: Option<mover::Progress>,
    /// The session whose `skipped` files are moved (`ArchiveOthers::from_queue`); they leave
    /// its list once moved. `None`: files of a scan, and Input is scanned again.
    queue: Option<uuid::Uuid>,
}

fn move_progress(mover: &Mover, progress: &mover::Progress) -> Event {
    Event::MoveProgress {
        done: progress.done,
        total: progress.total,
        bytes_done: progress.bytes_done,
        bytes_total: progress.bytes_total,
        current: progress.current.clone(),
        into_input: matches!(mover.purpose(), mover::Purpose::IntoInput { .. }),
    }
}

/// The commands that scan, plan, extract or start work, or start another move: refused while
/// files are being moved out of or into Input, so nothing reads Input while it changes.
/// Settings, Pause and closing stay available.
fn waits_for_move(command: &Command) -> bool {
    matches!(
        command,
        Command::ScanInput(_)
            | Command::Plan(_)
            | Command::StartBatch(_)
            | Command::ExtractArchives { .. }
            | Command::AnswerTools { .. }
            | Command::ConfirmPlan { .. }
            | Command::Start(_)
            | Command::ArchiveOthers { .. }
            | Command::InspectDrop { .. }
            | Command::MoveIntoInput { .. }
            | Command::Resume
            | Command::RetryFailed
            | Command::RetryFailedJobs(_)
    )
}

/// An archive file as `Actor::remembered` knows it: its path, size and modified time.
type Remembered = (PathBuf, u64, u128);

/// The password attempts of the archive being extracted (`archive::Attempts`). Lives only
/// in memory, so passwords never reach the checkpoint.
struct Extraction {
    attempts: archive::Attempts,
    /// Passwords read from the vault, before duplicates and unusable ones are left out.
    vault: usize,
    /// Why the vault could not be read; reported only when the archive needs a password.
    vault_error: Option<String>,
    /// The listing without a password failed because the headers are encrypted. A listing
    /// with a password then proves that password right before anything is extracted.
    headers_encrypted: bool,
    source_fingerprints: Option<Vec<crate::input::Fingerprint>>,
}

/// Image headers read for the memory estimate (`estimate`), and how long the reads took.
#[derive(Default)]
struct Probed {
    estimates: HashMap<uuid::Uuid, u64>,
    count: u64,
    total: Duration,
    max: Duration,
}

/// Reads the headers of the next pending images for their memory estimate on threads of its
/// own, ahead of dispatch, and wakes the loop when one is read. On a hard disk busy with the
/// images in flight one such read took 150 ms on average (300 ms at most); on the engine
/// thread that was most of each job start, and every command waited behind it. Several
/// threads read at once, so the reads do not cap how fast jobs start (one thread allowed
/// about seven starts a second on that disk).
struct Prober {
    /// `None` reads at once on the calling thread (tests, which expect the first tick to
    /// start jobs).
    requests: Option<Sender<Job>>,
    shared: Arc<Mutex<Probed>>,
    /// Jobs asked for and not started yet.
    requested: HashSet<uuid::Uuid>,
    /// `estimate`; tests pass a slow one, standing in for a busy disk.
    estimator: fn(&Job) -> u64,
}
impl Prober {
    const THREADS: usize = 4;
    fn spawn(wake: Option<Wake>) -> Self {
        Self::spawn_with(wake, estimate)
    }
    fn spawn_with(wake: Option<Wake>, estimator: fn(&Job) -> u64) -> Self {
        let (requests, receive) = mpsc::channel::<Job>();
        let receive = Arc::new(Mutex::new(receive));
        let shared = Arc::new(Mutex::new(Probed::default()));
        let mut spawned = 0;
        for _ in 0..Self::THREADS {
            let (receive, results, wake) = (receive.clone(), shared.clone(), wake.clone());
            // Not joined: each ends with the engine's sender, after at most one header read.
            let thread = thread::Builder::new()
                .name("image-probe".into())
                .spawn(move || {
                    loop {
                        let job = match receive.lock().map(|r| r.recv()) {
                            Ok(Ok(job)) => job,
                            _ => return,
                        };
                        let started = Instant::now();
                        // A header that makes the reader panic still gets an estimate, so
                        // dispatch never waits for one that does not come.
                        let estimate =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                estimator(&job)
                            }))
                            .unwrap_or(job.source_size + (16 << 20));
                        let took = started.elapsed();
                        let mut probed = results.lock().unwrap_or_else(|e| e.into_inner());
                        probed.estimates.insert(job.id, estimate);
                        probed.count += 1;
                        probed.total += took;
                        probed.max = probed.max.max(took);
                        drop(probed);
                        if let Some(wake) = &wake {
                            wake();
                        }
                    }
                });
            spawned += usize::from(thread.is_ok());
        }
        Self {
            // Without a thread the engine reads the headers itself, as before.
            requests: (spawned > 0).then_some(requests),
            shared,
            requested: HashSet::new(),
            estimator,
        }
    }
    #[cfg(test)]
    fn inline() -> Self {
        Self {
            requests: None,
            shared: Arc::default(),
            requested: HashSet::new(),
            estimator: estimate,
        }
    }
    /// Ask for the estimate of `job` once.
    fn request(&mut self, job: &Job) {
        if !self.requested.insert(job.id) {
            return;
        }
        let job = match &self.requests {
            Some(requests) => match requests.send(job.clone()) {
                Ok(()) => return,
                Err(error) => error.0,
            },
            None => job.clone(),
        };
        let estimate = (self.estimator)(&job);
        let mut probed = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        probed.estimates.insert(job.id, estimate);
    }
    /// The estimate of `job` once its header was read.
    fn estimate(&self, job: &Job) -> Option<u64> {
        let probed = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        probed.estimates.get(&job.id).copied()
    }
    /// The job started (or will be asked for again after a retry).
    fn forget(&mut self, job: uuid::Uuid) {
        self.requested.remove(&job);
        let mut probed = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        probed.estimates.remove(&job);
    }
    /// The read times since the previous call.
    fn take_stats(&self) -> Probed {
        let mut probed = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let taken = Probed {
            estimates: HashMap::new(),
            count: probed.count,
            total: probed.total,
            max: probed.max,
        };
        (probed.count, probed.total, probed.max) = (0, Duration::ZERO, Duration::ZERO);
        taken
    }
}

/// Last part of a tool's captured output, for diagnostics.
fn tail(text: &str) -> String {
    let start = text.len().saturating_sub(2000);
    let start = (start..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len());
    text[start..].trim().to_owned()
}

fn utc(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339()
}

impl Actor {
    fn queue_sound(&self, settings: SoundSettings, batch: Option<uuid::Uuid>) -> Result<()> {
        self.record(
            "INFO",
            if settings.enabled {
                "sound_requested"
            } else {
                "sound_disabled"
            },
            None,
            json!({"repeats":settings.repeats,"batch_id":batch}),
        )?;
        if let Some(player) = &self.audio
            && let Err(error) = player.enqueue(settings, batch)
        {
            self.record(
                "WARN",
                "sound_not_queued",
                None,
                json!({"error":format!("{error:#}")}),
            )?;
            let _ = self.send.send(Event::Error(format!(
                "Sound could not be queued: {error:#}"
            )));
        }
        Ok(())
    }
    fn notify_completion(&mut self) -> Result<()> {
        let Some(s) = &mut self.session else {
            return Ok(());
        };
        if s.completion_notified {
            return Ok(());
        }
        s.completion_notified = true;
        let settings = s.config.sound;
        let shutdown = s.config.shutdown;
        let (completed, failed) = (s.completed(), s.failed());
        let id = s.id;
        // At most once: commit the claim before scheduling playback or shutdown, so a
        // crash in between loses the action instead of replaying it after restart.
        self.save()?;
        let sound = self.queue_sound(settings, Some(id));
        self.schedule_shutdown(id, shutdown, completed, failed)?;
        sound
    }
    /// App-level state beside the checkpoint, so a new scan or cleanup never removes it.
    fn shutdown_record(&self) -> PathBuf {
        self.checkpoint.with_file_name("pending-shutdown.json")
    }
    fn clear_shutdown_record(&mut self, reason: &str) -> Result<()> {
        self.shutdown = None;
        match power::clear_pending(&self.shutdown_record()) {
            Ok(()) => self.record(
                "INFO",
                "shutdown_record_cleared",
                None,
                json!({"reason":reason,"path":self.shutdown_record()}),
            ),
            Err(error) => {
                let message = format!("{error:#}");
                let _ = self.send.send(Event::Error(format!(
                    "The shutdown record could not be removed, so a stale countdown may appear after a restart: {message}"
                )));
                self.record(
                    "ERROR",
                    "shutdown_record_failed",
                    None,
                    json!({"reason":reason,"error":message,"path":self.shutdown_record()}),
                )
            }
        }
    }
    /// Show the countdown of a shutdown scheduled before the app was restarted. Windows
    /// offers no simple query for a pending shutdown, so the record is the only evidence.
    fn restore_shutdown(&mut self) -> Result<()> {
        let pending = match power::load_pending(&self.shutdown_record()) {
            Ok(Some(pending)) => pending,
            Ok(None) => return Ok(()),
            Err(error) => {
                self.record(
                    "WARN",
                    "shutdown_record_invalid",
                    None,
                    json!({"error":format!("{error:#}")}),
                )?;
                return self.clear_shutdown_record("unreadable");
            }
        };
        let now = self.power.now();
        let boot = self.power.boot_time();
        if let Err(error) = &boot {
            self.record(
                "WARN",
                "boot_time_unavailable",
                None,
                json!({"error":format!("{error:#}")}),
            )?;
        }
        let data = json!({"batch_id":pending.batch_id,"scheduled_at":utc(pending.scheduled_at),
            "deadline":utc(pending.deadline),"now":utc(now),"boot_time":boot.as_ref().ok().map(|b|utc(*b))});
        // A boot after scheduling means the shutdown happened or the machine restarted.
        let stale = if pending.deadline <= now {
            Some("deadline_passed")
        } else if boot.is_ok_and(|b| b > pending.scheduled_at) {
            Some("rebooted")
        } else {
            None
        };
        if let Some(reason) = stale {
            self.record("INFO", "shutdown_record_stale", None, data)?;
            return self.clear_shutdown_record(reason);
        }
        self.shutdown = Some(pending);
        let _ = self.send.send(Event::ShutdownScheduled {
            pending,
            restored: true,
        });
        self.record("INFO", "shutdown_restored", None, data)
    }
    fn cancel_shutdown(&mut self) -> Result<()> {
        match self.power.abort() {
            Ok(outcome) => {
                let (event, name) = match outcome {
                    Abort::Cancelled => (Event::ShutdownCancelled, "shutdown_cancelled"),
                    Abort::NothingPending => (Event::ShutdownNotPending, "shutdown_not_pending"),
                };
                let _ = self.send.send(event);
                self.record("INFO", name, None, json!({}))?;
                self.clear_shutdown_record(name)
            }
            Err(error) => {
                // Never assume the abort worked: the shutdown may still be pending, so the
                // record and the banner stay.
                let message = format!("{error:#}");
                let _ = self.send.send(Event::ShutdownCancelFailed(message.clone()));
                self.record(
                    "ERROR",
                    "shutdown_cancel_failed",
                    None,
                    json!({"error":message}),
                )
            }
        }
    }
    /// Parallel images changed while a queue exists. Running jobs go on; dispatch respects
    /// the new limit from its next turn. During a run the new limit is logged and sent: a
    /// fixed number as it is, Auto from the latest load sample.
    fn set_parallel(&mut self, parallel: Parallel) -> Result<()> {
        let parallel = match parallel {
            Parallel::Auto => Parallel::Auto,
            Parallel::Fixed(n) => Parallel::Fixed(n.clamp(1, Parallel::MAX_FIXED)),
        };
        let s = self
            .session
            .as_mut()
            .context("No queue is loaded; the setting applies to the next scan")?;
        let from = s.config.parallel;
        s.config.parallel = parallel;
        let state = s.state;
        self.record(
            "INFO",
            "parallel_setting_changed",
            None,
            json!({"from":from,"to":parallel,"state":state,"in_flight":self.active.len()}),
        )?;
        if self.dispatching && from != parallel {
            match parallel {
                Parallel::Auto => {
                    let mut decision = self.controller.start(self.load);
                    decision.reason = parallel::Reason::Setting;
                    self.record_limit(&decision)?;
                }
                Parallel::Fixed(n) => {
                    let _ = self.send.send(Event::Parallel {
                        limit: usize::from(n),
                        auto: false,
                    });
                    self.record(
                        "INFO",
                        "parallel_limit_changed",
                        None,
                        json!({"mode":"Fixed","from":null,"to":n,"reason":"setting","cores":self.cores,"in_flight":self.active.len()}),
                    )?;
                }
            }
        }
        self.save()
    }
    fn set_shutdown(&mut self, settings: ShutdownSettings) -> Result<()> {
        if let Err(error) = settings.validate() {
            // Reported instead of failing the command: a command error pauses a running batch.
            let message = format!("{error:#}");
            let _ = self.send.send(Event::Error(message.clone()));
            return self.record(
                "WARN",
                "shutdown_setting_rejected",
                None,
                json!({"setting":settings,"error":message}),
            );
        }
        let Some(s) = &mut self.session else {
            return Ok(()); // Without a batch the setting travels with the next scan.
        };
        let previous = s.config.shutdown;
        s.config.shutdown = settings;
        let data = json!({"previous":previous,"setting":settings,"state":s.state,
            "already_finished":s.completion_notified});
        self.save()?;
        self.record("INFO", "shutdown_setting_changed", None, data)
    }
    /// Only reached through the claimed completion of a running batch. A batch with failed
    /// jobs still shuts down; the failure count is recorded with the event.
    fn schedule_shutdown(
        &mut self,
        batch: uuid::Uuid,
        settings: ShutdownSettings,
        completed: usize,
        failed: usize,
    ) -> Result<()> {
        if !settings.enabled {
            return self.record("INFO", "shutdown_disabled", None, json!({}));
        }
        let seconds = settings.delay_seconds();
        let mut data = json!({"delay_minutes":settings.delay_minutes,"seconds":seconds,"completed":completed,"failed":failed});
        match settings
            .validate()
            .and_then(|_| self.power.schedule(seconds))
        {
            // Tell the GUI before logging, so a log failure cannot hide a pending shutdown.
            Ok(()) => {
                let pending = PendingShutdown::new(batch, self.power.now(), seconds);
                self.shutdown = Some(pending);
                let _ = self.send.send(Event::ShutdownScheduled {
                    pending,
                    restored: false,
                });
                let saved = power::save_pending(&self.shutdown_record(), &pending);
                data["deadline"] = json!(utc(pending.deadline));
                data["record_saved"] = json!(saved.is_ok());
                self.record(
                    if failed > 0 { "WARN" } else { "INFO" },
                    "shutdown_scheduled",
                    None,
                    data,
                )?;
                if let Err(error) = saved {
                    let message = format!("{error:#}");
                    let _ = self.send.send(Event::Error(format!(
                        "Shutdown is scheduled, but its countdown will not be shown again after a restart: {message}"
                    )));
                    self.record(
                        "ERROR",
                        "shutdown_record_failed",
                        None,
                        json!({"reason":"save","error":message,"path":self.shutdown_record()}),
                    )?;
                }
                Ok(())
            }
            Err(error) => {
                let message = format!("{error:#}");
                let _ = self.send.send(Event::Error(format!(
                    "Shutdown could not be scheduled: {message}"
                )));
                data["error"] = json!(message);
                self.record("ERROR", "shutdown_failed", None, data)
            }
        }
    }
    fn poll_audio(&self) -> Result<()> {
        while let Some(report) = self.audio_reports.as_ref().and_then(|r| r.try_recv().ok()) {
            if let Some(log) = &self.log {
                log.event(if report.error.is_some(){"WARN"}else{"INFO"},report.event,report.batch,None,
                json!({"request_id":report.request,"repeats":report.repeats,"error":report.error}))?;
            }
            if let Some(error) = report.error {
                let _ = self
                    .send
                    .send(Event::Error(format!("Completion sound failed: {error}")));
            }
        }
        Ok(())
    }
    /// Inspect the paths (asking to confirm a missing or non-empty output), plan, and check
    /// the tools the plan needs (asking what to do when one fails). `without` plans the files
    /// that need a failing tool as Failed instead of asking.
    fn request_plan(
        &mut self,
        mut config: Config,
        approved: Option<paths::Review>,
        without: bool,
        start: bool,
    ) -> Result<()> {
        ensure!(
            self.active.is_empty()
                && self
                    .session
                    .as_ref()
                    .is_none_or(|s| matches!(s.state, BatchState::Finished | BatchState::Stopped)),
            "A batch is already loaded"
        );
        ensure!(
            self.pending_plan.is_none(),
            "A path confirmation is already pending"
        );
        ensure!(
            self.pending_tools.is_none(),
            "A question about the conversion tools is already open"
        );
        if start {
            config.auto_extract = false;
            let (inventory, _) = crate::input::scan(&config.input)?;
            if inventory.archive_sets > 0 {
                self.scanned(inventory, false)?;
                anyhow::bail!("Input contains archives. Extract them before starting the batch.");
            }
        }
        let review = paths::inspect(&config)?;
        let warning = if start {
            review.warning_for("start the batch")
        } else {
            review.warning()
        };
        if let Some((title, message)) = warning
            && approved.as_ref() != Some(&review)
        {
            let request_id = uuid::Uuid::new_v4();
            self.record("WARN","path_confirmation_requested",None,json!({"request_id":request_id,"input":review.input,"output":review.output,"missing_output":review.missing_output,"nonempty_output":review.nonempty_output}))?;
            self.pending_plan = Some((request_id, config, review, start));
            let _ = self.send.send(Event::ConfirmationRequired {
                request_id,
                title: title.into(),
                message,
            });
            return Ok(());
        }
        // Validate all destinations, or the archive folder names, before creation.
        let mut planned = match planner::plan(config.clone()) {
            Ok(planned) => planned,
            Err(error) => {
                if let Some(collision) = error.downcast_ref::<archive::Collision>() {
                    self.record(
                        "WARN",
                        "archive_collision_rejected",
                        None,
                        json!({"archive":collision.archive,"folder":collision.name,
                            "with":collision.with,"with_archive":collision.with_archive}),
                    )?;
                }
                return Err(error);
            }
        };
        // HandBrakeCLI and 7-Zip run before any folder is created, only when needed.
        let needs = self.tool_needs(&planned)?;
        if !needs.is_empty() && !without {
            let request_id = uuid::Uuid::new_v4();
            self.record(
                "WARN",
                "tools_required",
                None,
                json!({"request_id":request_id,"needs":needs}),
            )?;
            self.pending_tools = Some((request_id, config, review, start));
            let _ = self.send.send(Event::ToolsRequired { request_id, needs });
            return Ok(());
        }
        for need in &needs {
            let failed = plan_without(&mut planned, need.tool);
            self.record(
                "WARN",
                "tool_skipped_at_scan",
                None,
                json!({"tool":need.tool,"path":need.path,"error":need.error,"failed":failed}),
            )?;
        }
        if planned.extracting || start {
            planned.state = BatchState::Running;
        }
        review.prepare_output()?;
        if let Some(previous) = &self.session {
            cleanup_workspace(&self.log, previous)?;
        }
        self.session = Some(planned);
        self.save()?;
        self.record_archives()?;
        self.check_vault()?;
        self.record_skipped()?;
        self.record_animated_gifs(0)
    }

    fn request_extraction(&mut self, config: Config, setup: ArchiveSetup) -> Result<()> {
        ensure!(
            self.active.is_empty()
                && self
                    .session
                    .as_ref()
                    .is_none_or(|s| matches!(s.state, BatchState::Finished | BatchState::Stopped))
                && self.pending_plan.is_none()
                && self.pending_tools.is_none(),
            "Close the current queue before extracting another batch"
        );
        let (inventory, found) = crate::input::scan(&config.input)?;
        if found.is_empty() {
            self.scanned(inventory, false)?;
            return Ok(());
        }
        let review = paths::inspect_extraction(&config)?;
        ensure!(
            review.input == inventory.input,
            "Input changed since it was scanned"
        );
        let planned = planner::plan_extraction(config, setup, review, &found)?;
        if let Some(need) = self.tool_needs(&planned)?.into_iter().next() {
            anyhow::bail!("{SEVENZIP_NOT_SET_UP}\n{}", need.error);
        }
        let archived = &planned
            .archive_setup
            .as_ref()
            .context("Missing archive setup")?
            .archived_originals;
        fs::create_dir_all(archived).context("Cannot create Archived originals")?;
        ensure!(
            archived.canonicalize()? == *archived,
            "Archived originals changed while setting up extraction"
        );
        if let Some(previous) = &self.session {
            cleanup_workspace(&self.log, previous)?;
        }
        self.session = Some(planned);
        self.save()?;
        self.record_archives()?;
        self.check_vault()
    }
    /// A scan that found archives able to take a password reads the vault once, so a file
    /// that exists but cannot be read is reported now, without blocking the scan, instead of
    /// only when an archive turns out to need a password. A missing vault is an empty one.
    /// The notice and the log name the problem, never the file's contents.
    fn check_vault(&self) -> Result<()> {
        let Some(s) = self.session.as_ref().filter(|s| s.extracting) else {
            return Ok(());
        };
        let archives = s
            .archives()
            .filter(|j| j.state == JobState::Pending)
            .filter(|j| archive::format_of(&j.input).is_some_and(|f| f.takes_password()))
            .count();
        if archives == 0 {
            return Ok(());
        }
        let Err(error) = vault::load(&s.config.vault) else {
            return Ok(());
        };
        let reason = format!("{error:#}");
        self.record(
            "WARN",
            "archive_vault_unreadable",
            None,
            json!({"vault":s.config.vault,"error":reason,"archives":archives}),
        )?;
        let _ = self.send.send(Event::Notice(format!(
            "Archive password vault can't be read: {reason}. Archives that need a password will fail until it is fixed."
        )));
        Ok(())
    }
    /// Log each archive of a new Auto-extract scan, its consumed volumes, and an archive
    /// that failed at the scan already (a missing first volume).
    fn record_archives(&self) -> Result<()> {
        let Some(s) = self.session.as_ref().filter(|s| s.extracting) else {
            return Ok(());
        };
        for job in s.archives() {
            self.record(
                "INFO",
                "archive_discovered",
                Some(job.id),
                json!({"archive":job.input,"folder":job.output,"extraction":job.staging,
                    "format":archive::format_of(&job.input).map(|f|f.name()),
                    "bytes":job.source_size,"volumes":job.volumes.len()+1}),
            )?;
            for volume in &job.volumes {
                self.record(
                    "INFO",
                    "archive_volume_consumed",
                    Some(job.id),
                    json!({"archive":job.input,"volume":volume}),
                )?;
            }
            if let JobState::Failed(error) = &job.state {
                self.record(
                    "ERROR",
                    "archive_extraction_failed",
                    Some(job.id),
                    json!({"archive":job.input,"class":job.failure,"error":error,
                        "exit_code":null,"stderr_tail":"","partial_removed":true}),
                )?;
            }
        }
        Ok(())
    }
    /// The tools the plan needs that fail their check. HandBrakeCLI is checked when the scan
    /// found videos to convert (with Auto-extract, the videos in the source; those inside
    /// archives are checked once they are extracted, `fail_videos_without_handbrake`). 7-Zip is
    /// checked when it found root archives to extract: it must run, list the needed formats and
    /// extract a tiny test archive.
    fn tool_needs(&mut self, s: &Session) -> Result<Vec<ToolNeed>> {
        let mut needs = Vec::new();
        let videos = if s.archive_setup.is_some() {
            0
        } else if s.extracting {
            source_videos(&s.config)
        } else {
            s.jobs
                .iter()
                .filter(|j| j.kind == Kind::Video && j.state == JobState::Pending)
                .count()
        };
        if videos > 0 {
            let tool = s.config.handbrake.clone();
            let result = self.check_handbrake(&tool);
            self.record(
                if result.is_ok() { "INFO" } else { "ERROR" },
                "handbrake_tool_checked",
                None,
                json!({"path":tool,"videos":videos,"version":result.as_ref().ok(),
                    "error":result.as_ref().err().map(|e|format!("{e:#}"))}),
            )?;
            if let Err(error) = result {
                needs.push(ToolNeed {
                    tool: Tool::HandBrake,
                    files: videos,
                    path: tool,
                    error: format!("{error:#}"),
                });
            }
        }
        let mut formats: Vec<archive::Format> = Vec::new();
        for job in s.archives().filter(|j| j.state == JobState::Pending) {
            if let Some(format) = archive::format_of(&job.input)
                && !formats.contains(&format)
            {
                formats.push(format);
            }
        }
        if !formats.is_empty() {
            let tool = &s.config.sevenzip;
            let result = self.archiver.check(tool, &formats);
            self.record(
                if result.is_ok() { "INFO" } else { "ERROR" },
                "archive_tool_checked",
                None,
                json!({"path":tool,"formats":formats.iter().map(|f|f.name()).collect::<Vec<_>>(),
                    "error":result.as_ref().err().map(|e|format!("{e:#}"))}),
            )?;
            if let Err(error) = result {
                needs.push(ToolNeed {
                    tool: Tool::SevenZip,
                    files: s
                        .archives()
                        .filter(|j| j.state == JobState::Pending)
                        .count(),
                    path: tool.clone(),
                    error: format!("{error:#}"),
                });
            }
        }
        Ok(needs)
    }
    /// HandBrakeCLI `--version`, once per file (a changed file is checked again). Returns
    /// the version, or "checked" for a file that passed before.
    fn check_handbrake(&mut self, path: &Path) -> Result<String> {
        let stamp = fs::metadata(path)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| (m.len(), m.modified().ok()));
        if let Some(stamp) = stamp
            && self.handbrake_checked.get(path) == Some(&stamp)
        {
            return Ok("checked".into());
        }
        let version = (self.handbrake_check)(path)?;
        if let Some(stamp) = stamp {
            self.handbrake_checked.insert(path.to_path_buf(), stamp);
        }
        Ok(version)
    }
    /// Videos that were just planned (from extracted archives) while HandBrakeCLI does not
    /// work are failed with `HANDBRAKE_NOT_SET_UP` and a notice, as after "Continue without
    /// videos": Retry failed takes them once it is set up.
    fn fail_videos_without_handbrake(&mut self) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        let videos = s
            .jobs
            .iter()
            .filter(|j| j.kind == Kind::Video && j.state == JobState::Pending)
            .count();
        if videos == 0 {
            return Ok(());
        }
        let tool = s.config.handbrake.clone();
        let Err(error) = self.check_handbrake(&tool) else {
            return Ok(());
        };
        let s = self.session.as_mut().context("Missing session")?;
        let failed = plan_without(s, Tool::HandBrake);
        self.record(
            "WARN",
            "handbrake_missing_videos_failed",
            None,
            json!({"path":tool,"failed":failed,"error":format!("{error:#}")}),
        )?;
        let _ = self.send.send(Event::Notice(format!(
            "{} need HandBrakeCLI, which is not set up, so they are marked failed. Set it up with Set up tools under Advanced, then Retry failed.",
            Tool::HandBrake.files(failed)
        )));
        Ok(())
    }
    /// Prepare the extraction of a pending archive and launch its first attempt. `Ok(Err(_))`
    /// means the archive failed (it changed, is damaged, no password opens it, it holds links,
    /// does not fit, or 7-Zip cannot start); `Err` is an engine error.
    fn start_archive(&mut self, index: usize) -> Result<std::result::Result<Conversion, Failure>> {
        use crate::model::ArchiveFailure as Class;
        let s = self.session.as_ref().context("Missing session")?;
        let job = &s.jobs[index];
        if s.archive_setup.is_some() {
            let parent = job.input.parent().context("Missing archive parent")?;
            if parent.canonicalize().ok().as_deref() != Some(parent) {
                return Ok(Err(Failure::new(
                    Class::Other,
                    "The archive folder changed since extraction began.",
                )));
            }
        }
        if let Some(first) = archive::later_volume(&job.input) {
            return Ok(Err(Failure::new(
                Class::Corrupt,
                format!("The first volume {first} of this multi-volume archive is missing."),
            )));
        }
        if planner::fingerprint(&job.input).ok() != Some((job.source_size, job.source_modified)) {
            return Ok(Err(Failure::new(
                Class::Other,
                "The archive changed or disappeared since the scan. Scan again.",
            )));
        }
        let format = archive::format_of(&job.input).context("Unknown archive format")?;
        // Read for every archive, so a password added since the scan is tried. An unreadable
        // vault matters only if the archive turns out to need a password.
        let (vault, vault_error) = if format.takes_password() {
            match vault::load(&s.config.vault) {
                Ok(passwords) => (passwords, None),
                Err(error) => (Vec::new(), Some(format!("{error:#}"))),
            }
        } else {
            (Vec::new(), None)
        };
        let key = (job.input.clone(), job.source_size, job.source_modified);
        let attempts = archive::Attempts::new(format, &vault, self.remembered.get(&key));
        let source_fingerprints = if s.archive_setup.is_some() {
            match crate::input::original_fingerprints(job) {
                Ok(fingerprints) => Some(fingerprints),
                Err(error) => {
                    return Ok(Err(Failure::new(
                        Class::Other,
                        format!("Cannot read the archive volumes: {error:#}"),
                    )));
                }
            }
        } else {
            None
        };
        self.extraction = Some(Extraction {
            attempts,
            vault: vault.len(),
            vault_error,
            headers_encrypted: false,
            source_fingerprints,
        });
        self.next_attempt(index)
    }
    /// Launch the next attempt of the archive being extracted: list it with the next password
    /// (none first), then extract with it, from an empty folder. An attempt that fails as
    /// Password required moves on to the next password, without extracting when the listing
    /// already shows that; any other failure ends the attempts. Logged as "attempt k of N",
    /// never with the password.
    fn next_attempt(&mut self, index: usize) -> Result<std::result::Result<Conversion, Failure>> {
        use crate::model::ArchiveFailure as Class;
        loop {
            let s = self.session.as_ref().context("Missing session")?;
            let job = &s.jobs[index];
            let (input, staging) = (job.input.clone(), job.staging.clone());
            let (job_id, volumes, tool) = (job.id, job.volumes.len(), s.config.sevenzip.clone());
            let format = archive::format_of(&input).context("Unknown archive format")?;
            let extraction = self.extraction.as_mut().context("Missing extraction")?;
            let Some(password) = extraction.attempts.next_password() else {
                return Ok(Err(archive::passwords_failed(
                    extraction.attempts.total() - 1,
                    extraction.vault_error.as_deref(),
                )));
            };
            let (attempt, total) = (extraction.attempts.made(), extraction.attempts.total());
            // A partial folder from a Force stop, a crash or the previous attempt.
            archive::remove_folder(&staging)?;
            let parent = staging.parent().context("Missing extraction folder")?;
            fs::create_dir_all(parent)?;
            let listing = match self.archiver.list(&tool, &input, password.as_ref()) {
                Err(error) if archive::tool_missing(&error) => {
                    return Ok(Err(Failure::new(
                        Class::ToolMissing,
                        format!(
                            "7-Zip was not found at {}. Set its path under Advanced · conversion tools.",
                            tool.display()
                        ),
                    )));
                }
                Err(error) => {
                    return Ok(Err(Failure::new(
                        Class::Other,
                        format!("7-Zip could not list the archive: {error:#}"),
                    )));
                }
                Ok(output) => match archive::read_listing(&output) {
                    Ok(listing) => listing,
                    // Encrypted headers: only the right password lists the archive.
                    Err(failure) if archive::retries(failure.class) => {
                        if password.is_none()
                            && let Some(extraction) = self.extraction.as_mut()
                        {
                            extraction.headers_encrypted = true;
                        }
                        self.attempt_failed(
                            job_id,
                            attempt,
                            total,
                            &failure,
                            "listing",
                            output.code,
                        )?;
                        continue;
                    }
                    Err(failure) => return Ok(Err(failure)),
                },
            };
            if listing.encrypted && password.is_none() {
                // Encrypted entries: extracting them without a password cannot work.
                let failure = archive::classify(Some(2), "Wrong password");
                self.attempt_failed(job_id, attempt, total, &failure, "listing", Some(0))?;
                continue;
            }
            if !listing.links.is_empty() {
                let shown: Vec<_> = listing.links.iter().take(5).cloned().collect();
                return Ok(Err(Failure::new(
                    Class::Corrupt,
                    format!(
                        "The archive contains links ({}{}). Links are not extracted, for safety.",
                        shown.join(", "),
                        if listing.links.len() > shown.len() {
                            ", …"
                        } else {
                            ""
                        }
                    ),
                )));
            }
            let available = fs2::available_space(parent).context("Cannot read the free space")?;
            if let Err(failure) = archive::check_space(listing.bytes, available) {
                self.record(
                    "WARN",
                    "archive_space_check_failed",
                    Some(job_id),
                    json!({"archive":input,"needed":listing.bytes,"available":available,
                        "workspace":parent}),
                )?;
                return Ok(Err(failure));
            }
            let extract = archive::Extract {
                archive: &input,
                target: &staging,
                format,
                password: password.as_ref(),
            };
            let process = match self.archiver.extract(&tool, &extract) {
                Ok(process) => process,
                Err(error) => {
                    let class = if archive::tool_missing(&error) {
                        Class::ToolMissing
                    } else {
                        Class::Other
                    };
                    return Ok(Err(Failure::new(
                        class,
                        format!("7-Zip could not be started: {error:#}"),
                    )));
                }
            };
            let text = |args: Vec<std::ffi::OsString>| {
                args.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            };
            // The arguments never hold a password: a password goes to stdin.
            self.record(
                "INFO",
                "archive_extraction_started",
                Some(job_id),
                json!({"archive":input,"target":staging,"format":format.name(),
                    "converter_pid":process.id(),"executable":tool,"entries":listing.files,
                    "unpacked_bytes":listing.bytes,"listed":format.lists_entries(),
                    "free_bytes":available,"volumes":volumes+1,"attempt":attempt,"attempts":total,
                    "args":text(extract.args()),"upstream_args":extract.upstream_args().map(text)}),
            )?;
            // Headers only this password opens: it is the right one, even if the extraction is
            // stopped before it ends.
            if password.is_some()
                && self
                    .extraction
                    .as_ref()
                    .is_some_and(|e| e.headers_encrypted)
            {
                self.remember(index);
            }
            return Ok(Ok(process));
        }
    }
    /// One attempt failed as Password required; the next password is tried.
    fn attempt_failed(
        &self,
        job: uuid::Uuid,
        attempt: usize,
        attempts: usize,
        failure: &Failure,
        stage: &str,
        exit_code: Option<i32>,
    ) -> Result<()> {
        self.record(
            "INFO",
            "archive_attempt_failed",
            Some(job),
            json!({"attempt":attempt,"attempts":attempts,"class":failure.class,"stage":stage,
                "exit_code":exit_code}),
        )
    }
    /// Keep the password of the current attempt for this archive, in memory only.
    fn remember(&mut self, index: usize) {
        let (Some(s), Some(extraction)) = (&self.session, &self.extraction) else {
            return;
        };
        if let Some(password) = extraction.attempts.current() {
            let job = &s.jobs[index];
            self.remembered.insert(
                (job.input.clone(), job.source_size, job.source_modified),
                password.clone(),
            );
        }
    }
    /// Mark an archive failed and remove what it extracted. Ends its password attempts.
    fn fail_archive(
        &mut self,
        index: usize,
        failure: Failure,
        exit_code: Option<i32>,
        output: &str,
    ) -> Result<()> {
        let extraction = self.extraction.take();
        let attempts = extraction.as_ref().map_or(0, |e| e.attempts.made() as u32);
        // The vault as this archive read it: how many passwords, or why it was unreadable.
        let (vault_passwords, vault_error) =
            extraction.map_or((None, None), |e| (Some(e.vault), e.vault_error));
        self.started = None;
        let s = self.session.as_mut().context("Missing session")?;
        let job = &mut s.jobs[index];
        let awaiting_commit = s.archive_setup.is_some() && crate::input::has_receipt(&job.staging)?;
        let removed = !awaiting_commit && archive::remove_folder(&job.staging).is_ok();
        job.state = JobState::Failed(failure.message.clone());
        job.failure = Some(failure.class);
        job.attempts = attempts;
        let data = json!({"archive":job.input,"class":failure.class,"error":failure.message,
            "exit_code":exit_code,"stderr_tail":tail(output),"partial_removed":removed,
            "attempts":attempts,"vault":s.config.vault,"vault_passwords":vault_passwords,
            "vault_error":vault_error});
        let job_id = job.id;
        self.record("ERROR", "archive_extraction_failed", Some(job_id), data)
    }
    /// A finished 7-Zip run: check what it wrote, or classify why it failed. Password
    /// required moves on to the next vault password; the archive stays the current job.
    fn finish_archive(&mut self, index: usize, mut process: Conversion) -> Result<()> {
        let code = process.exit_code();
        let output = process.output();
        let s = self.session.as_ref().context("Missing session")?;
        let known: Vec<PathBuf> = s.archives().map(|j| j.staging.clone()).collect();
        let staging = s.jobs[index].staging.clone();
        let late = !s.extracting;
        let exit = code.as_ref().ok().copied().flatten();
        let result = match code {
            Ok(Some(0)) => archive::verify(&staging, &known),
            Ok(code) => Err(archive::classify(code, &output)),
            Err(error) => Err(Failure::new(
                crate::model::ArchiveFailure::Other,
                format!("Cannot collect the 7-Zip result: {error:#}"),
            )),
        };
        match result {
            Ok(extracted) => {
                if s.archive_setup.is_some()
                    && let Err(error) = crate::input::commit_archive(
                        s,
                        index,
                        self.extraction
                            .as_ref()
                            .and_then(|e| e.source_fingerprints.as_deref()),
                    )
                {
                    self.fail_archive(
                        index,
                        Failure::new(
                            crate::model::ArchiveFailure::Other,
                            format!("Cannot finish archiving the originals: {error:#}"),
                        ),
                        exit,
                        "",
                    )?;
                    return self.finish_step(index);
                }
                self.remember(index);
                let (attempt, attempts) = self
                    .extraction
                    .take()
                    .map_or((1, 1), |e| (e.attempts.made(), e.attempts.total()));
                let elapsed = self.started.take().map(|t| t.elapsed());
                let s = self.session.as_mut().context("Missing session")?;
                let job = &mut s.jobs[index];
                job.state = JobState::Completed;
                job.failure = None;
                job.attempts = attempt as u32;
                let data = json!({"archive":job.input,"target":job.staging,
                    "files":extracted.files,"bytes":extracted.bytes,"attempt":attempt,
                    "attempts":attempts,"elapsed_ms":elapsed.map(|e|e.as_millis() as u64)});
                let job_id = job.id;
                self.record("INFO", "archive_extraction_finished", Some(job_id), data)?;
                if late {
                    self.append_archive(index)?;
                }
            }
            Err(failure) if archive::retries(failure.class) && self.extraction.is_some() => {
                let extraction = self.extraction.as_ref().context("Missing extraction")?;
                let (attempt, total) = (extraction.attempts.made(), extraction.attempts.total());
                let job_id = self.session.as_ref().map(|s| s.jobs[index].id);
                let job_id = job_id.context("Missing session")?;
                self.attempt_failed(job_id, attempt, total, &failure, "extraction", exit)?;
                self.stall = None;
                match self.next_attempt(index)? {
                    // Still the running archive, also while pausing: Pause waits for it.
                    Ok(process) => {
                        self.active.push((index, process));
                        return self.save();
                    }
                    Err(failure) => self.fail_archive(index, failure, exit, &output)?,
                }
            }
            Err(failure) => self.fail_archive(index, failure, exit, &output)?,
        }
        self.finish_step(index)
    }
    /// An archive extracted again after the batch started (Retry failed): plan its files on
    /// their own and append them to the queue (`planner::plan_archive`), so they are converted
    /// or copied and published like the rest. When that fails, the archive fails instead and
    /// its folder is removed; no other job changes.
    fn append_archive(&mut self, index: usize) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        let id = s.jobs[index].id;
        match planner::plan_archive(s, id) {
            Ok(planned) => {
                let s = self.session.as_mut().context("Missing session")?;
                let (files, folders) = (planned.jobs.len(), planned.folders.len());
                let appended = s.jobs.len();
                planned.append(s);
                let data = json!({"archive":s.jobs[index].input,"files":files,"folders":folders,
                    "jobs":s.jobs.len(),"state":s.state});
                self.record("INFO", "archive_files_appended", Some(id), data)?;
                self.record_animated_gifs(appended)?;
                self.fail_videos_without_handbrake()
            }
            Err(error) => self.fail_archive(
                index,
                Failure::new(
                    crate::model::ArchiveFailure::Other,
                    format!(
                        "Extracted, but its files could not be added to the queue, so they were discarded: {error:#}"
                    ),
                ),
                None,
                "",
            ),
        }
    }
    /// Every archive is extracted or failed: plan the files from the source and the
    /// extracted folders, then wait in Ready for Start. A plan that fails discards the
    /// extracted data and leaves the queue to be set up again, like a refused scan.
    fn finish_extraction(&mut self) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        if s.archive_setup.is_some() {
            return self.finish_input_extraction();
        }
        let planned = planner::plan_files(s);
        let s = self.session.as_mut().context("Missing session")?;
        match planned {
            Ok(planned) => {
                planned.apply(s);
                s.state = BatchState::Ready;
                self.fail_videos_without_handbrake()?;
                let s = self.session.as_mut().context("Missing session")?;
                let files = s.jobs.iter().filter(|j| j.kind != Kind::Archive).count();
                let extracted = s
                    .archives()
                    .filter(|j| j.state == JobState::Completed)
                    .count();
                let data = json!({"files":files,"extracted":extracted,
                    "failed":s.archives().count()-extracted,"folders":s.folders.len()});
                self.save()?;
                self.record("INFO", "archives_planned", None, data)?;
                self.record_skipped()?;
                self.record_animated_gifs(0)?;
                self.publish();
                Ok(())
            }
            Err(error) => {
                let s = self.session.as_ref().context("Missing session")?;
                cleanup_workspace(&self.log, s)?;
                let s = self.session.as_mut().context("Missing session")?;
                reset_extraction(s);
                s.state = BatchState::Stopped;
                self.save()?;
                self.publish();
                Err(error.context(
                    "The queue could not be planned after extracting the archives, so the extracted files were discarded. Fix the cause and scan again",
                ))
            }
        }
    }

    fn finish_input_extraction(&mut self) -> Result<()> {
        let s = self
            .session
            .as_mut()
            .context("Missing extraction session")?;
        let setup = s.archive_setup.as_ref().context("Missing archive setup")?;
        if s.failed() > 0 {
            s.state = BatchState::Ready;
            let input = s.config.input.clone();
            self.save()?;
            self.publish();
            let (inventory, _) = crate::input::scan(&input)?;
            self.scanned(inventory, false)?;
            return Ok(());
        }
        let config = s.config.clone();
        let auto_start = setup.start_after_extract;
        cleanup_workspace(&self.log, s)?;
        s.state = BatchState::Stopped;
        s.extracting = false;
        s.jobs.clear();
        self.save()?;
        self.publish();
        let (inventory, _) = crate::input::scan(&config.input)?;
        let clean = inventory.archive_sets == 0;
        self.scanned(inventory, false)?;
        if auto_start && clean {
            if config.output.as_os_str().is_empty() {
                let _ = self.send.send(Event::Notice(
                    "Extraction finished. Choose Output before starting the batch.".into(),
                ));
                return Ok(());
            }
            self.request_plan(config, None, false, true)?;
            if self.pending_plan.is_none() && self.pending_tools.is_none() {
                self.publish();
            }
        }
        Ok(())
    }
    /// Log the system files a copy-only scan left out: the count and the first paths.
    /// Log the files the plan left out. A converting batch leaves out every file that is not
    /// media and says so, so none is missing from the output unnoticed; a copy-only batch
    /// leaves out system files only, which is logged.
    fn record_skipped(&self) -> Result<()> {
        let Some(s) = self.session.as_ref().filter(|s| !s.skipped.is_empty()) else {
            return Ok(());
        };
        const SHOWN: usize = 50;
        let paths: Vec<_> = s.skipped.iter().take(SHOWN).collect();
        if !s.config.convert {
            let data = json!({"count":s.skipped.len(),"paths":paths,
                "truncated":s.skipped.len()>SHOWN,"names":SYSTEM_FILES});
            return self.record("INFO", "system_files_skipped", None, data);
        }
        let types = crate::input::extension_counts(&s.skipped, 5);
        let data = json!({"count":s.skipped.len(),"paths":paths,
            "truncated":s.skipped.len()>SHOWN,"types":types});
        self.record("INFO", "non_media_left_out", None, data)?;
        let _ = self.send.send(Event::Notice(match s.skipped.len() {
            1 => format!("1 file is not an image or video and is left out of the batch ({types}). It stays in Input."),
            n => format!("{n} files are not images or videos and are left out of the batch ({types}). They stay in Input."),
        }));
        Ok(())
    }
    /// Log the animated GIFs a converting scan planned as copies (jobs from `from` on), and
    /// tell the user, so no animation turns into a still JPEG unnoticed. With Convert on, a
    /// copy job is always one of them (`planner::plan_sources`).
    fn record_animated_gifs(&self, from: usize) -> Result<()> {
        let Some(s) = self.session.as_ref().filter(|s| s.config.convert) else {
            return Ok(());
        };
        let paths: Vec<_> = s
            .jobs
            .iter()
            .skip(from)
            .filter(|j| j.kind == Kind::Copy)
            .map(|j| &j.input)
            .collect();
        if paths.is_empty() {
            return Ok(());
        }
        const SHOWN: usize = 50;
        let data = json!({"count":paths.len(),"paths":&paths[..paths.len().min(SHOWN)],
            "truncated":paths.len()>SHOWN});
        self.record("INFO", "animated_gifs_copied", None, data)?;
        // The event keeps its name; animated WebPs are among its paths.
        let gifs = paths.iter().all(|p| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
        });
        let _ = self.send.send(Event::Notice(match (paths.len(), gifs) {
            (1, true) => "1 animated GIF will be copied unchanged: converting it to JPEG would keep only its first frame.".into(),
            (n, true) => format!("{n} animated GIFs will be copied unchanged: converting them to JPEG would keep only their first frame."),
            (1, false) => "1 animated image will be copied unchanged: converting it to JPEG would keep only its first frame.".into(),
            (n, false) => format!("{n} animated images (GIF or WebP) will be copied unchanged: converting them to JPEG would keep only their first frame."),
        }));
        Ok(())
    }
    /// Read the source `creation_time` before encoding, so the staged encode can get it back.
    /// A source the reader cannot read fails here, before HandBrake runs: the app could not
    /// tell whether the output would lose a date. A file in no container that keeps a date
    /// reads as untagged (logged as a warning when the container is unknown).
    fn read_creation_time(&mut self, index: usize) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        let job = &s.jobs[index];
        let reading = match self.media.read(&job.input) {
            Ok(reading) => reading,
            Err(error) => {
                self.record(
                    "ERROR",
                    "metadata_read_failed",
                    Some(job.id),
                    json!({"input":job.input,"problem":error.problem,"error":error.to_string()}),
                )?;
                anyhow::bail!(
                    "Cannot read the recording date (creation_time) of the source, so the video was not encoded: {error}"
                );
            }
        };
        let found = reading.creation_time();
        self.record(
            if reading.warning.is_some() {
                "WARN"
            } else {
                "INFO"
            },
            "metadata_read",
            Some(job.id),
            json!({"input":job.input,"container":reading.container.name(),
                "creation_time":found.map(|f|&f.0.value),"tag":found.map(|f|f.1.name()),
                "source":found.map(|f|&f.0.source),"warning":reading.warning}),
        )?;
        let (value, tag) = found.map(|(f, tag)| (f.value.clone(), tag)).unzip();
        let s = self.session.as_mut().context("Missing session")?;
        s.jobs[index].creation_time = value;
        s.jobs[index].creation_tag = tag;
        Ok(())
    }
    /// Check the encode kept for a restore-only run. `Ok(Err(reason))` means it is missing,
    /// not an MP4 or damaged, and the job is converted again; `Err` fails the job and keeps
    /// the encode, because a file that cannot be read (another program holds it, a disk
    /// error) says nothing about an encode that may have taken hours.
    fn check_kept_encode(&mut self, index: usize) -> Result<std::result::Result<(), String>> {
        let s = self.session.as_ref().context("Missing session")?;
        let job = &s.jobs[index];
        if job.creation_time.is_none() {
            return Ok(Err("the source creation_time was not recorded".into()));
        }
        match fs::metadata(&job.staging) {
            Ok(m) if m.len() > 0 => {}
            Ok(_) => return Ok(Err("the kept encode is empty".into())),
            Err(error) => return Ok(Err(format!("the kept encode is missing: {error}"))),
        }
        match self.media.read(&job.staging) {
            Ok(reading) if reading.container == metadata::Container::Mp4 => Ok(Ok(())),
            Ok(reading) => Ok(Err(format!(
                "the kept encode is not an MP4 ({})",
                reading.container.name()
            ))),
            Err(error) if error.problem == Problem::Io => {
                Err(anyhow::Error::new(error).context("The kept encode could not be read"))
            }
            Err(error) => Ok(Err(format!("the kept encode is damaged: {error}"))),
        }
    }
    /// Write the source's `creation_time` into the staged encode in place, then read it back.
    /// It changes a few dozen bytes and takes milliseconds, so it runs right here on the
    /// engine thread: no process starts, and Pause and Force stop have nothing to wait for.
    /// The job is Staged afterwards, or Failed without ever being published undated.
    fn restore(&mut self, index: usize) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        let job = &s.jobs[index];
        let value = job
            .creation_time
            .clone()
            .context("Missing creation_time for the metadata step")?;
        let started = Instant::now();
        let media = &mut self.media;
        let result = media.restore(&job.staging, &value).and_then(|restored| {
            metadata::carries(&media.read(&job.staging)?, &value)?;
            Ok(restored)
        });
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let restored = match result {
            Ok(restored) => restored,
            Err(error) => return self.fail_restore(index, error.problem, &error),
        };
        let s = self.session.as_mut().context("Missing session")?;
        let job = &mut s.jobs[index];
        job.state = JobState::Staged;
        job.step = Step::Convert; // Nothing is left to run for this job.
        let job_id = job.id;
        let restored = json!({"staging":job.staging,"creation_time":value,
            "tag":job.creation_tag.map(|t|t.name()),"boxes":restored.boxes,
            "changed":restored.changed,"moov_offset":restored.moov_offset,"ms":ms});
        let staged = json!({"staging":job.staging,"creation_time":value});
        self.record("INFO", "metadata_restored", Some(job_id), restored)?;
        self.record("INFO", "conversion_staged", Some(job_id), staged)
    }
    /// The date could not be restored: the job fails and is never published without it. A
    /// damaged encode is removed, so Retry failed converts the video again; otherwise the
    /// encode stays in staging and Retry failed runs only the restore.
    fn fail_restore(
        &mut self,
        index: usize,
        problem: Problem,
        error: &dyn std::fmt::Display,
    ) -> Result<()> {
        let s = self.session.as_mut().context("Missing session")?;
        let job = &mut s.jobs[index];
        let damaged = problem == Problem::Damaged;
        let removal = if damaged {
            job.step = Step::Convert;
            match fs::remove_file(&job.staging) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Some(e.to_string()),
                _ => None,
            }
        } else {
            None
        };
        job.state = JobState::Failed(if damaged {
            format!(
                "Could not restore the recording date (creation_time): {error}. The converted video is damaged and was discarded; Retry failed converts it again."
            )
        } else {
            format!(
                "Could not restore the recording date (creation_time): {error}. The converted video is kept; Retry failed runs only this step."
            )
        });
        let data = json!({"error":error.to_string(),"problem":problem,"creation_time":job.creation_time,
            "tag":job.creation_tag.map(|t|t.name()),"staging":job.staging,
            "encode_kept":job.staging.is_file(),"step":job.step,"removal_error":removal});
        let job_id = job.id;
        self.record("ERROR", "metadata_restore_failed", Some(job_id), data)
    }
    /// A finished HandBrake run, copy or image conversion. A video whose source has a
    /// `creation_time` gets it back at once (`restore`), as part of the current file.
    fn finish_conversion(&mut self, index: usize, mut process: Conversion) -> Result<()> {
        let s = self.session.as_mut().context("Missing session")?;
        let job = &mut s.jobs[index];
        let converter_pid = process.id();
        let result = process.finish().and_then(|_| {
            let size = fs::metadata(&job.staging)?.len();
            if job.kind == Kind::Copy {
                // An empty source is a valid copy; a short one is not.
                ensure!(
                    size == job.source_size,
                    "The copy has {size} bytes instead of {}",
                    job.source_size
                );
            } else {
                ensure!(size > 0, "Converter produced an empty file");
            }
            // The copy and image workers flushed their file already; HandBrake does not.
            if job.kind == Kind::Video {
                fs::OpenOptions::new()
                    .write(true)
                    .open(&job.staging)?
                    .sync_all()?;
            }
            Ok(())
        });
        // An image that keeps its transparency is published as a WebP (or as its own PNG or
        // WebP), not under the `.jpg` the planner gave it.
        let result = result.and_then(|()| match process.image_outcome() {
            Some(outcome) => set_output_extension(s, index, outcome.extension),
            None => Ok(()),
        });
        let job = &mut s.jobs[index];
        let restore = result.is_ok() && job.kind == Kind::Video && job.creation_time.is_some();
        job.state = match result {
            Ok(()) => JobState::Staged,
            Err(error) => JobState::Failed(format!("{error:#}")),
        };
        let job_id = job.id;
        let failed = matches!(job.state, JobState::Failed(_));
        if restore {
            job.step = Step::Metadata;
            job.state = JobState::Running; // Still the current file until the date is back.
            let bytes = fs::metadata(&job.staging).map(|m| m.len()).ok();
            let data = json!({"converter_pid":converter_pid,"staging":job.staging,"bytes":bytes,"creation_time":job.creation_time});
            self.record("INFO", "conversion_encoded", Some(job_id), data)?;
            // Before the encode is touched: a crash in the restore resumes with only the
            // restore, and HandBrake does not run again.
            self.save()?;
            self.restore(index)?;
        } else {
            let mut data = json!({"converter_pid":converter_pid,"state":job.state,"staging":job.staging,
                "output":job.output,"creation_time":job.creation_time});
            // Sizes and the time of each step of an image converted in the app.
            if let Some(outcome) = process.image_outcome() {
                data["image"] = json!(outcome);
                data["format"] = json!(outcome.output_format);
                data["alpha"] = json!(outcome.alpha);
            }
            self.record(
                if failed { "ERROR" } else { "INFO" },
                if failed {
                    "conversion_failed"
                } else {
                    "conversion_staged"
                },
                Some(job_id),
                data,
            )?;
        }
        self.finish_step(index)?;
        let job = &self.session.as_ref().context("Missing session")?.jobs[index];
        if failed && job.staging.exists() {
            fs::remove_file(&job.staging)?;
        }
        Ok(())
    }
    /// A step of the job at `index` ended: settle a pause once nothing runs, then
    /// checkpoint. At once for a state change, a video or an archive; an image or a copy
    /// within `save_interval`, because one that is staged but not yet in the checkpoint is
    /// only converted again after a crash.
    fn finish_step(&mut self, index: usize) -> Result<()> {
        let mut transition = false;
        if let Some(s) = &mut self.session
            && self.active.is_empty()
            && s.state == BatchState::Pausing
        {
            s.state = BatchState::Paused;
            transition = true;
        }
        let steady = self
            .session
            .as_ref()
            .is_some_and(|s| matches!(s.jobs[index].kind, Kind::Image | Kind::Copy));
        if transition || !steady {
            self.save()
        } else {
            self.save_later()
        }
    }
    /// Prepare and launch the next step of a pending job.
    fn start_job(&mut self, index: usize) -> Result<Start> {
        let s = self.session.as_mut().context("Missing session")?;
        if s.jobs[index].kind == Kind::Image {
            // Checked on the worker thread: on a hard disk busy with the images in flight
            // these few file system calls took up to 350 ms on the engine thread. A source
            // that changed fails the job when it is collected (`conversion_failed`); an
            // output already published from its staging file is Staged, and finalization
            // finds it linked and completes it.
            let job = s.jobs[index].clone();
            return Conversion::spawn_image(
                &s.jobs[index],
                &s.config,
                self.wake.clone(),
                move || prepare_job(&job),
            )
            .map(Start::Running);
        }
        if prepare_job(&s.jobs[index])? {
            return Ok(Start::Published);
        }
        if s.jobs[index].step == Step::Metadata {
            match self.check_kept_encode(index)? {
                Ok(()) => {
                    let s = self.session.as_ref().context("Missing session")?;
                    let job = &s.jobs[index];
                    let data = json!({"staging":job.staging,"creation_time":job.creation_time});
                    self.record("INFO", "metadata_retry_restore_only", Some(job.id), data)?;
                    return Ok(Start::Restore);
                }
                Err(reason) => {
                    let s = self.session.as_mut().context("Missing session")?;
                    let job = &mut s.jobs[index];
                    job.step = Step::Convert;
                    let data = json!({"staging":job.staging,"reason":reason});
                    let job_id = job.id;
                    self.record("WARN", "metadata_encode_missing", Some(job_id), data)?;
                    let s = self.session.as_ref().context("Missing session")?;
                    prepare_job(&s.jobs[index])?; // Removes what is left of the encode.
                }
            }
        }
        let s = self.session.as_ref().context("Missing session")?;
        if s.jobs[index].kind == Kind::Video {
            self.read_creation_time(index)?;
        }
        let s = self.session.as_ref().context("Missing session")?;
        Conversion::spawn_with(&s.jobs[index], &s.config, self.wake.clone()).map(Start::Running)
    }
    /// Stop an extraction whose output has not grown for `stall_timeout`, and fail it.
    fn watch_stall(&mut self, index: usize) -> Result<()> {
        let Some(at) = self.active.iter().position(|(i, _)| *i == index) else {
            return Ok(());
        };
        let process = &self.active[at].1;
        let seen = process.output_len();
        match self.stall {
            Some((bytes, since)) if bytes == seen => {
                if since.elapsed() < self.stall_timeout {
                    return Ok(());
                }
            }
            _ => {
                self.stall = Some((seen, Instant::now()));
                return Ok(());
            }
        }
        let (_, mut process) = self.active.remove(at);
        process.stop()?;
        let output = process.output();
        self.stall = None;
        self.started = None;
        let minutes = self.stall_timeout.as_secs() / 60;
        let failure = Failure::new(
            crate::model::ArchiveFailure::Other,
            format!(
                "7-Zip wrote no output for {} and was stopped.",
                if minutes > 0 {
                    format!("{minutes} minutes")
                } else {
                    format!("{} seconds", self.stall_timeout.as_secs())
                }
            ),
        );
        self.fail_archive(index, failure, None, &output)?;
        self.finish_step(index)?;
        self.publish();
        Ok(())
    }
    fn record(
        &self,
        level: &str,
        event: &str,
        job: Option<uuid::Uuid>,
        data: serde_json::Value,
    ) -> Result<()> {
        if let Some(log) = &self.log {
            log.event(level, event, self.session.as_ref().map(|s| s.id), job, data)?;
        }
        Ok(())
    }
    /// Send the session to the GUI now: after a command, a state change, or a video's or an
    /// archive's step.
    fn publish(&self) {
        if let Some(s) = &self.session {
            let _ = self.send.send(Event::Snapshot(Box::new(s.clone())));
            self.snapshot.set(Some(Instant::now()));
            self.snapshot_due.set(false);
            self.urgent.set(false);
        }
    }
    /// Steady progress of image and copy jobs: send it with the next snapshot, at most every
    /// `snapshot_interval`, so many short jobs in flight do not flood the GUI.
    fn publish_soon(&self) {
        if self
            .snapshot
            .get()
            .is_none_or(|t| t.elapsed() >= self.snapshot_interval)
        {
            self.publish();
        } else {
            self.snapshot_due.set(true);
        }
    }
    fn publish_due(&self) {
        if self.snapshot_due.get() {
            self.publish_soon();
        }
    }
    /// Write the checkpoint now. Then remove the staging files of the jobs it records
    /// completed.
    fn save(&self) -> Result<()> {
        let Some(s) = &self.session else {
            return Ok(());
        };
        let started = Instant::now();
        let bytes = session::save(s, &self.checkpoint)?;
        let took = started.elapsed();
        {
            let mut c = self.checkpoints.borrow_mut();
            c.last = Some(Instant::now());
            c.due = false;
            c.saves += 1;
            c.total += took;
            c.max = c.max.max(took);
            c.bytes = bytes;
        }
        let unlink = std::mem::take(&mut *self.unlink.borrow_mut());
        for path in unlink {
            if path.exists() {
                fs::remove_file(&path)?;
            }
        }
        self.record("INFO","checkpoint_saved",None,json!({"state":s.state,"completed":s.completed(),"failed":s.failed(),
            "staged":s.jobs.iter().filter(|j|j.state==JobState::Staged).count(),"total":s.jobs.len(),"checkpoint":self.checkpoint,
            "save_ms":took.as_secs_f64()*1000.0,"bytes":bytes}))
    }
    /// Steady progress (an image or copy started or ended, a file published): write the
    /// checkpoint now if the last write is `save_interval` old, otherwise with the next one.
    fn save_later(&self) -> Result<()> {
        let mut c = self.checkpoints.borrow_mut();
        if c.last.is_none_or(|t| t.elapsed() >= self.save_interval) {
            drop(c);
            return self.save();
        }
        c.coalesced += 1;
        c.due = true;
        Ok(())
    }
    /// The throttled write, once its interval has passed.
    fn save_due(&self) -> Result<()> {
        if self.checkpoints.borrow().due {
            self.save_later()?;
        }
        Ok(())
    }
    /// Checkpoint writes so far, logged when a batch finishes.
    fn record_checkpoint_stats(&self) -> Result<()> {
        let c = self.checkpoints.borrow();
        let data = json!({"saves":c.saves,"coalesced":c.coalesced,
            "total_ms":(c.total.as_secs_f64()*1000.0).round(),
            "mean_ms":if c.saves>0 {c.total.as_secs_f64()*1000.0/c.saves as f64} else {0.0},
            "max_ms":c.max.as_secs_f64()*1000.0,"bytes":c.bytes,
            "interval_ms":self.save_interval.as_millis() as u64,"peak_in_flight":self.peak});
        drop(c);
        self.record("INFO", "checkpoint_stats", None, data)
    }
    /// Stop every job in flight (they are asked to stop at the same time), remove their
    /// partial files and requeue them; the batch becomes Paused.
    fn stop(&mut self) -> Result<()> {
        for (_, process) in &self.active {
            process.cancel();
        }
        let active = std::mem::take(&mut self.active);
        self.progress.clear();
        self.reserved.clear();
        for (index, mut process) in active {
            let job_id = self.session.as_ref().map(|s| s.jobs[index].id);
            self.record(
                "INFO",
                "converter_stop_requested",
                job_id,
                json!({"converter_pid":process.id()}),
            )?;
            process.stop()?; // Reap before removing a file or advertising Paused.
            self.record(
                "INFO",
                "converter_reaped",
                job_id,
                json!({"converter_pid":process.id()}),
            )?;
            self.started = None;
            self.stall = None;
            let s = self.session.as_mut().context("Missing active session")?;
            let job = &mut s.jobs[index];
            // Only a conversion is ever in flight: the date restore of a finished encode
            // runs on this thread and ends before a command is handled.
            let partial = job.staging.clone();
            if job.kind == Kind::Archive {
                // The partly extracted folder; the archive is extracted again from the start,
                // its password attempts too (a password that already worked goes first).
                self.extraction = None;
                archive::remove_folder(&partial)?;
            } else if job.step == Step::Convert
                && job.output.exists()
                && same_file::is_same_file(&partial, &job.output).unwrap_or(false)
            {
                // An image found already published (`start_job`): its staging file is the
                // published output, so it is kept and finalization completes the job.
                job.state = JobState::Staged;
                let data = json!({"staging":job.staging,"output":job.output,"state":job.state});
                self.record("INFO", "published_kept", job_id, data)?;
                continue;
            } else if job.step == Step::Convert && partial.exists() {
                fs::remove_file(&partial)?;
            }
            job.state = JobState::Pending;
            let data =
                json!({"staging":job.staging,"partial":partial,"step":job.step,"state":job.state});
            self.record("INFO", "partial_removed_requeued", job_id, data)?;
        }
        // A job whose result an error left uncollected is not in flight any more either.
        if let Some(s) = &mut self.session {
            for job in s.jobs.iter_mut().filter(|j| j.state == JobState::Running) {
                job.state = JobState::Pending;
            }
        }
        if let Some(s) = &mut self.session
            && matches!(
                s.state,
                BatchState::Running | BatchState::Pausing | BatchState::Finalizing
            )
        {
            s.state = BatchState::Paused;
        }
        self.save()?;
        self.publish();
        Ok(())
    }
    fn command(&mut self, command: Command) -> Result<bool> {
        if let Command::Log { level, event, data } = command {
            self.record(level, event, None, data)?;
            return Ok(false);
        }
        if let Command::Wake = command {
            self.stats.wakes += 1;
            return Ok(false); // `run` ticks right after every command.
        }
        if let Command::ListArchives {
            archives,
            sevenzip,
            vault,
        } = command
        {
            self.list_archives(archives, sevenzip, vault)?;
            return Ok(false);
        }
        if let Command::StopListing = command {
            self.stop_listing()?;
            return Ok(false);
        }
        if let Some(moving) = &self.moving
            && waits_for_move(&command)
        {
            anyhow::bail!(match moving.mover.purpose() {
                mover::Purpose::Archive { .. } =>
                    "Wait until the files have been moved to Archived originals.",
                mover::Purpose::IntoInput { .. } =>
                    "Wait until the files have been moved into Input.",
            });
        }
        // A scan builds a new tree, and an open queue or a closing window lists nothing.
        if matches!(
            command,
            Command::ScanInput(_)
                | Command::Plan(_)
                | Command::StartBatch(_)
                | Command::ExtractArchives { .. }
                | Command::Start(_)
                | Command::Resume
                | Command::RetryFailed
                | Command::RetryFailedJobs(_)
                | Command::Shutdown
        ) {
            self.stop_listing()?;
        }
        if let Command::ScanInput(input) = &command {
            ensure!(
                self.active.is_empty()
                    && self.session.as_ref().is_none_or(|s| matches!(
                        s.state,
                        BatchState::Finished | BatchState::Stopped
                    )),
                "Close the current queue before scanning Input"
            );
            let (inventory, _) = crate::input::scan(input)?;
            self.scanned(inventory, true)?;
            return Ok(false);
        }
        let command_name = command.name();
        let waited = self.waited.take();
        self.stats.commands += 1;
        self.stats.wait_max = self.stats.wait_max.max(waited.unwrap_or_default());
        let queued_ms = waited.map(|d| (d.as_secs_f64() * 10000.0).round() / 10.0);
        let details = match &command {
            Command::Plan(config) => {
                json!({"command":command_name,"config":config,"queued_ms":queued_ms})
            }
            Command::RetryFailed => {
                json!({"command":command_name,"scope":"all","before_state":self.session.as_ref().map(|s|s.state),"queued_ms":queued_ms})
            }
            Command::RetryFailedJobs(ids) => {
                json!({"command":command_name,"scope":"jobs","jobs":ids.len(),"before_state":self.session.as_ref().map(|s|s.state),"queued_ms":queued_ms})
            }
            _ => {
                json!({"command":command_name,"before_state":self.session.as_ref().map(|s|s.state),"queued_ms":queued_ms})
            }
        };
        self.record("INFO", "command_received", None, details)?;
        match command {
            Command::TestSound(mut settings) => {
                settings.enabled = true;
                settings.validate()?;
                self.queue_sound(settings, None)?;
                let _ = self.send.send(Event::Notice(
                    "Sound test requested. Check your audio device and volume.".into(),
                ));
            }
            Command::Plan(config) => {
                self.request_plan(config, None, false, false)?;
            }
            Command::StartBatch(config) => {
                self.request_plan(config, None, false, true)?;
            }
            Command::ExtractArchives { config, setup } => {
                self.request_extraction(config, setup)?;
            }
            Command::AnswerTools { request_id, answer } => {
                ensure!(
                    self.pending_tools
                        .as_ref()
                        .is_some_and(|p| p.0 == request_id),
                    "This question about the conversion tools is no longer current. Scan again."
                );
                let (_, mut config, review, start) =
                    self.pending_tools.take().context("Missing pending plan")?;
                let name = match &answer {
                    ToolAnswer::Retry { .. } => "retry",
                    ToolAnswer::Continue => "continue",
                    ToolAnswer::Cancel => "cancel",
                };
                self.record(
                    "INFO",
                    "tools_answered",
                    None,
                    json!({"request_id":request_id,"answer":name}),
                )?;
                match answer {
                    ToolAnswer::Retry {
                        handbrake,
                        sevenzip,
                    } => {
                        config.handbrake = handbrake;
                        config.sevenzip = sevenzip;
                        self.request_plan(config, Some(review), false, start)?;
                    }
                    ToolAnswer::Continue => self.request_plan(config, Some(review), true, start)?,
                    ToolAnswer::Cancel => {
                        let _ = self.send.send(Event::PlanCancelled);
                    }
                }
            }
            Command::SetTools {
                handbrake,
                sevenzip,
            } => {
                if let Some(s) = &mut self.session {
                    let data = json!({"from":{"handbrake":s.config.handbrake,"sevenzip":s.config.sevenzip},
                        "to":{"handbrake":handbrake,"sevenzip":sevenzip},"state":s.state});
                    s.config.handbrake = handbrake;
                    s.config.sevenzip = sevenzip;
                    self.save()?;
                    self.record("INFO", "tools_changed", None, data)?;
                }
            }
            Command::ConfirmPlan {
                request_id,
                accepted,
            } => {
                ensure!(
                    self.pending_plan
                        .as_ref()
                        .is_some_and(|p| p.0 == request_id),
                    "This path confirmation is no longer current. Scan again."
                );
                let (_, config, review, start) =
                    self.pending_plan.take().context("Missing pending plan")?;
                self.record(
                    "INFO",
                    "path_confirmation_answered",
                    None,
                    json!({"request_id":request_id,"accepted":accepted,"output":review.output}),
                )?;
                if accepted {
                    self.request_plan(config, Some(review), false, start)?;
                } else {
                    let _ = self.send.send(Event::PlanCancelled);
                }
            }
            Command::Log { .. }
            | Command::Wake
            | Command::ScanInput(_)
            | Command::ListArchives { .. }
            | Command::StopListing => {}
            Command::ArchiveOthers {
                input,
                archived,
                from_queue,
            } => {
                ensure!(
                    self.active.is_empty()
                        && self.session.as_ref().is_none_or(|s| matches!(
                            s.state,
                            BatchState::Ready | BatchState::Finished | BatchState::Stopped
                        )),
                    "Close the current queue before moving files out of Input"
                );
                let (moves, queue) = match &self.session {
                    Some(s) if from_queue => (
                        crate::input::moves_to_archived(
                            &s.config.input,
                            &archived,
                            &s.config.output,
                            s.skipped_in_input(),
                        )?,
                        Some(s.id),
                    ),
                    _ => (crate::input::others_to_archive(&input, &archived)?, None),
                };
                self.start_move(moves, queue)?;
            }
            Command::StopMove => {
                if let Some(moving) = &self.moving {
                    moving.mover.stop();
                }
            }
            Command::InspectDrop { items, input } => {
                self.drop_allowed()?;
                let folder = paths::input_folder(&input)?;
                ensure!(!items.is_empty(), "Nothing was dropped.");
                let finished = Arc::new(AtomicBool::new(false));
                let worker = {
                    let items = items.clone();
                    crate::worker::worker("drop-inspect", finished.clone(), self.wake.clone(), {
                        move || crate::input::inspect_drop(&items, &folder)
                    })
                    .context("Cannot check the dropped items")?
                };
                // A drop inspected before is no longer current.
                self.dropping = Some(PendingDrop {
                    request_id: uuid::Uuid::new_v4(),
                    items,
                    input,
                    inspection: Inspection::Running { worker, finished },
                });
            }
            Command::MoveIntoInput {
                request_id,
                items,
                input,
            } => {
                self.drop_allowed()?;
                let pending = self.dropping.take_if(|p| {
                    p.request_id == request_id
                        && p.items == items
                        && p.input == input
                        && matches!(p.inspection, Inspection::Done(_))
                });
                let Some(PendingDrop {
                    inspection: Inspection::Done(found),
                    ..
                }) = pending
                else {
                    anyhow::bail!("This drop is no longer current. Drop the files again.");
                };
                let input = paths::input_folder(&input)?;
                const SHOWN: usize = 50;
                self.record(
                    "INFO",
                    "drop_move_started",
                    None,
                    json!({"request_id":request_id,"input":input,"items":&items[..items.len().min(SHOWN)],
                        "item_count":items.len(),"files":found.files,"bytes":found.bytes,
                        "folders":found.folders,"cross_volume":found.cross_volume}),
                )?;
                let drop = mover::IntoInput::new(input, items);
                self.track_move(Mover::start_into_input(drop, self.wake.clone())?, None);
            }
            Command::Shutdown => {
                // The file in progress is finished, the rest stay in Input; logged as usual.
                if let Some(moving) = &self.moving {
                    moving.mover.stop();
                    self.finish_move()?;
                }
                self.stop()?;
                self.audio.take();
                self.poll_audio()?;
                self.record("INFO", "engine_stopped", None, json!({}))?;
                return Ok(true);
            }
            Command::Start(mut s) => {
                ensure!(
                    self.active.is_empty()
                        && self.session.as_ref().is_none_or(|s| matches!(
                            s.state,
                            BatchState::Finished | BatchState::Stopped
                        )),
                    "A batch is already loaded"
                );
                // Older sessions may hold a delay outside today's range: clamp, don't refuse.
                let original = s.config.shutdown;
                s.config.shutdown = original.clamped();
                let clamped = s.config.shutdown;
                self.session = Some(s);
                if clamped != original {
                    self.record(
                        "WARN",
                        "shutdown_setting_clamped",
                        None,
                        json!({"from":original,"to":clamped}),
                    )?;
                    let _ = self.send.send(Event::Notice(format!(
                        "The restored shutdown delay of {} min was outside 1–1440 min and is now {} min.",
                        original.delay_minutes, clamped.delay_minutes
                    )));
                }
                self.save()?;
            }
            Command::Pause => {
                if let Some(s) = &mut self.session
                    && matches!(s.state, BatchState::Running | BatchState::Finalizing)
                {
                    s.state = if !self.active.is_empty() {
                        BatchState::Pausing
                    } else {
                        BatchState::Paused
                    };
                }
                self.save()?;
            }
            Command::Resume => {
                if let Some(s) = &self.session {
                    Self::check_working_folder(s)?;
                    if s.archive_setup.is_some() && s.state == BatchState::Ready {
                        anyhow::bail!("Retry the failed archives before starting the batch.");
                    }
                }
                if let Some(s) = &mut self.session
                    && matches!(s.state, BatchState::Ready | BatchState::Paused)
                {
                    s.state = BatchState::Running;
                }
                self.save()?;
            }
            Command::StopAndRequeue => self.stop()?,
            Command::SetShutdown(settings) => self.set_shutdown(settings)?,
            Command::SetParallel(parallel) => self.set_parallel(parallel)?,
            Command::CancelShutdown => self.cancel_shutdown()?,
            Command::RetryFailed => self.retry_failed(None)?,
            Command::RetryFailedJobs(ids) => self.retry_failed(Some(ids.into_iter().collect()))?,
            Command::CloseQueue => {
                ensure!(
                    self.active.is_empty(),
                    "Stop or pause the converter before closing the queue"
                );
                let mut refresh = None;
                if let Some(s) = &mut self.session {
                    if s.archive_setup.is_some() {
                        for job in s.archives().filter(|j| j.state != JobState::Completed) {
                            ensure!(
                                !crate::input::has_receipt(&job.staging)?,
                                "Retry the unfinished move to Archived originals before closing the extraction queue."
                            );
                        }
                    }
                    // Converted files are regenerable; source inputs are retained.
                    cleanup_workspace(&self.log, s)?;
                    for job in &mut s.jobs {
                        if job.state == JobState::Staged {
                            job.state = JobState::Pending;
                        }
                        job.step = Step::Convert; // Kept encodes went with the workspace.
                    }
                    // Extracted files went with it too: back to before the extraction.
                    if s.archive_setup.is_some() {
                        refresh = Some(s.config.input.clone());
                        s.jobs.clear();
                        s.extracting = false;
                    } else {
                        reset_extraction(s);
                    }
                    s.state = BatchState::Stopped;
                }
                self.save()?;
                if let Some(input) = refresh {
                    let (inventory, _) = crate::input::scan(&input)?;
                    self.scanned(inventory, false)?;
                }
            }
        }
        self.record(
            "INFO",
            "command_applied",
            None,
            json!({"command":command_name,"state":self.session.as_ref().map(|s|s.state),
            "session_schema":self.session.as_ref().map(|s|s.version),
            "workspace":self.session.as_ref().map(workspace::session_root)}),
        )?;
        if self.pending_plan.is_none() && self.pending_tools.is_none() {
            self.publish();
        }
        Ok(false)
    }
    /// Retry failed: queue the failed jobs again, or with `only` (one group's jobs) just the
    /// failed jobs among those IDs; the other failed jobs stay failed.
    fn retry_failed(&mut self, only: Option<HashSet<uuid::Uuid>>) -> Result<()> {
        let mut replanned = None;
        let mut appended = None;
        if let Some(s) = &mut self.session {
            let retried = |j: &Job| {
                matches!(j.state, JobState::Failed(_))
                    && only.as_ref().is_none_or(|ids| ids.contains(&j.id))
            };
            let failed_archives = s.archives().filter(|j| retried(j)).count();
            // Before any file was attempted, failed archives are extracted again and
            // the files planned anew. After that, a failed archive is extracted again
            // and appends only its own files (`append_archive`); failed files rerun.
            // Retrying some jobs never plans anew: that would reset the other groups as well,
            // so their archive appends its files at any time, as after Start.
            let replan = only.is_none() && failed_archives > 0 && s.replannable();
            // Ready: archives that failed at the scan, or files planned as Failed
            // because their tool was not set up.
            ensure!(
                self.active.is_empty()
                    && matches!(
                        s.state,
                        BatchState::Finished | BatchState::Paused | BatchState::Ready
                    ),
                "Pause before retrying"
            );
            if let Some(ids) = &only {
                let known: HashSet<uuid::Uuid> = s.jobs.iter().map(|j| j.id).collect();
                ensure!(
                    ids.iter().all(|id| known.contains(id)),
                    "Some of the files to retry are no longer in the queue"
                );
            }
            if replan {
                for j in &mut s.jobs {
                    if j.kind == Kind::Archive && matches!(j.state, JobState::Failed(_)) {
                        j.state = JobState::Pending;
                        j.failure = None;
                    }
                }
                s.jobs.retain(|j| j.kind == Kind::Archive);
                s.folders.clear();
                s.skipped.clear();
                s.extracting = true;
                s.completion_notified = false;
                // A queue that was waiting for Start extracts again at once, as after
                // a scan; a paused extraction continues on Resume.
                if s.state != BatchState::Paused {
                    s.state = BatchState::Running;
                }
                replanned = Some(failed_archives);
            } else {
                for j in &mut s.jobs {
                    if retried(j) {
                        j.state = JobState::Pending;
                        j.failure = None;
                        s.completion_notified = false;
                    }
                }
                if only.is_some()
                    && failed_archives > 0
                    && (s.extracting || s.archive_setup.is_some())
                {
                    // Some archives of an extraction pass, or of an extraction queue (Extract
                    // archives in the Input inventory, which has no files to append to): they
                    // rejoin the pass, which plans their files with the others, as Retry
                    // failed does for all of them. Paused, it continues on Resume.
                    s.extracting = true;
                    if s.state != BatchState::Paused {
                        s.state = BatchState::Running;
                    }
                } else {
                    // Archive jobs come first in the queue, so they extract before the
                    // pending files, and their files join the end of it.
                    if failed_archives > 0 {
                        appended = Some(failed_archives);
                    }
                    // A queue that never started keeps waiting for Start.
                    if s.state != BatchState::Ready {
                        s.state = BatchState::Paused;
                    }
                }
            }
        } else {
            ensure!(only.is_none(), "There is no queue to retry");
        }
        self.save()?;
        if let Some(archives) = replanned {
            self.record(
                "INFO",
                "archive_retry_replan",
                None,
                json!({"archives":archives}),
            )?;
        }
        if let Some(archives) = appended {
            self.record(
                "INFO",
                "archive_retry_append",
                None,
                json!({"archives":archives}),
            )?;
        }
        Ok(())
    }
    /// One round of the engine: collect the jobs that ended and send the progress of the
    /// others, then publish staged files while finalizing, or start pending jobs up to the
    /// limit while running. Snapshots of steady progress are coalesced (`publish_soon`).
    fn tick(&mut self) -> Result<()> {
        let started = Instant::now();
        let result = self.tick_inner();
        self.stats.tick(started.elapsed());
        self.end_of_run()?;
        result
    }
    /// Log `loop_stats` once the batch is no longer active, and start counting anew.
    fn end_of_run(&mut self) -> Result<()> {
        let state = self.session.as_ref().map(|s| s.state);
        let active = |s: Option<BatchState>| {
            matches!(
                s,
                Some(BatchState::Running | BatchState::Pausing | BatchState::Finalizing)
            )
        };
        if active(self.stats.state) && !active(state) {
            let probes = self.prober.take_stats();
            let data = self.stats.data(&probes);
            self.stats = LoopStats::default();
            self.record("INFO", "loop_stats", None, data)?;
        }
        self.stats.state = state;
        Ok(())
    }
    fn tick_inner(&mut self) -> Result<()> {
        self.again = false;
        // Still running past the deadline: the shutdown was cancelled or blocked elsewhere.
        if self
            .shutdown
            .is_some_and(|p| p.deadline <= self.power.now())
        {
            self.clear_shutdown_record("deadline_passed")?;
        }
        let phase = Instant::now();
        self.save_due()?;
        self.sample_load()?;
        self.stats.save_max = self.stats.save_max.max(phase.elapsed());
        // Before collecting: a worker that ends after this queues a new Wake.
        self.woken.swap(false, Ordering::AcqRel);
        let phase = Instant::now();
        self.collect()?;
        self.stats.collect_max = self.stats.collect_max.max(phase.elapsed());
        let state = self.session.as_ref().map(|s| s.state);
        let phase = Instant::now();
        let result = match state {
            Some(BatchState::Finalizing) if self.active.is_empty() => self.finalize(),
            Some(BatchState::Running) => self.dispatch(),
            _ => {
                self.dispatching = false;
                Ok(())
            }
        };
        self.stats.dispatch_max = self.stats.dispatch_max.max(phase.elapsed());
        // Every path publishes, an error too (`run` stops, which publishes). A job that ended
        // is reported with the jobs started after it in the same snapshot, so the GUI never
        // sees a running batch with nothing running between two files.
        if self.urgent.get() {
            self.publish();
        } else {
            self.publish_due();
        }
        result
    }
    /// A change for the next snapshot: at the end of this tick when `urgent` (a state change,
    /// a video's or an archive's step), otherwise within `snapshot_interval`.
    fn note(&self, urgent: bool) {
        if urgent {
            self.urgent.set(true);
        } else {
            self.snapshot_due.set(true);
        }
    }
    /// Start moving `moves` on the mover's thread and report its first progress at once, so
    /// the GUI shows the move before the first file is done.
    fn start_move(&mut self, moves: crate::input::Moves, queue: Option<uuid::Uuid>) -> Result<()> {
        self.record(
            "INFO",
            "non_media_move_started",
            None,
            json!({"input":moves.input,"archived":moves.archived,"files":moves.files.len(),
                "source":if queue.is_some() {"queue"} else {"scan"}}),
        )?;
        self.track_move(Mover::start(moves, self.wake.clone())?, queue);
        Ok(())
    }
    /// Poll a started move from now on (`collect_move`), first sending its progress.
    fn track_move(&mut self, mover: Mover, queue: Option<uuid::Uuid>) {
        let progress = mover.progress();
        let _ = self.send.send(move_progress(&mover, &progress));
        self.moving = Some(Moving {
            mover,
            sent: Some(progress),
            queue,
        });
    }
    /// Dropped files may move into Input only with no queue open (none, or one that finished
    /// or was stopped, with no job in flight), so a queue's source never changes under it.
    fn drop_allowed(&self) -> Result<()> {
        ensure!(
            self.active.is_empty()
                && self
                    .session
                    .as_ref()
                    .is_none_or(|s| matches!(s.state, BatchState::Finished | BatchState::Stopped)),
            "Close the current queue before moving files into Input."
        );
        Ok(())
    }
    /// Once the drop's inspection thread has ended, send its counts (`Event::DropInspected`)
    /// and keep them for the move, or report why it failed.
    fn collect_inspection(&mut self) -> Result<()> {
        let Some(mut pending) = self.dropping.take() else {
            return Ok(());
        };
        let Inspection::Running { finished, .. } = &pending.inspection else {
            self.dropping = Some(pending);
            return Ok(());
        };
        if !finished.load(Ordering::Acquire) {
            self.dropping = Some(pending);
            return Ok(());
        }
        let Inspection::Running { worker, .. } = std::mem::replace(
            &mut pending.inspection,
            Inspection::Done(Default::default()),
        ) else {
            return Ok(());
        };
        let found = match worker.join() {
            Ok(Ok(found)) => found,
            failed => {
                let error = match failed {
                    Ok(Err(error)) => format!("Cannot check the dropped items: {error:#}"),
                    _ => "The thread checking the dropped items panicked".to_owned(),
                };
                self.record(
                    "WARN",
                    "drop_inspection_failed",
                    None,
                    json!({"error":error}),
                )?;
                let _ = self.send.send(Event::Error(error));
                return Ok(());
            }
        };
        let request_id = pending.request_id;
        let _ = self.send.send(Event::DropInspected {
            request_id,
            files: found.files,
            bytes: found.bytes,
            folders: found.folders,
            cross_volume: found.cross_volume,
            collisions: found.collisions.clone(),
            rejected: found.rejected.clone(),
        });
        pending.inspection = Inspection::Done(found);
        self.dropping = Some(pending);
        Ok(())
    }
    /// Send the move's progress when it changed; once its thread has ended, finish it.
    fn collect_move(&mut self) -> Result<()> {
        let Some(moving) = &mut self.moving else {
            return Ok(());
        };
        let finished = moving.mover.finished();
        let progress = moving.mover.progress();
        if moving.sent.as_ref() != Some(&progress) {
            let _ = self.send.send(move_progress(&moving.mover, &progress));
            moving.sent = Some(progress);
        }
        if finished {
            self.finish_move()?;
        }
        Ok(())
    }
    /// Wait for the move's thread, log what it did (`non_media_archived`), tell the GUI
    /// (`MoveFinished`, then the notice) and scan Input again, or, for the files of a queue,
    /// take the moved ones off its `skipped` list and checkpoint that.
    fn finish_move(&mut self) -> Result<()> {
        let Some(Moving { mover, queue, .. }) = self.moving.take() else {
            return Ok(());
        };
        let purpose = mover.purpose().clone();
        let result = mover.join()?;
        let (input, archived) = match purpose {
            mover::Purpose::Archive { input, archived } => (input, archived),
            mover::Purpose::IntoInput { input } => return self.finish_drop_move(&input, result),
        };
        const SHOWN: usize = 50;
        let kept: Vec<_> = result
            .kept
            .iter()
            .take(SHOWN)
            .map(|(path, error)| json!({"path":path,"error":error}))
            .collect();
        self.record(
            if result.kept.is_empty() {
                "INFO"
            } else {
                "WARN"
            },
            "non_media_archived",
            None,
            json!({"archived":archived,"moved":result.moved.len(),
                "paths":&result.moved[..result.moved.len().min(SHOWN)],
                "kept":kept,"kept_count":result.kept.len(),"stopped":result.stopped}),
        )?;
        let _ = self.send.send(Event::MoveFinished {
            moved: result.moved.len(),
            kept: result.kept.len(),
            stopped: result.stopped,
        });
        if let Some(s) = self.session.as_mut().filter(|s| Some(s.id) == queue) {
            let moved: HashSet<&PathBuf> = result.moved.iter().collect();
            s.skipped.retain(|path| !moved.contains(path));
            self.save()?;
            self.publish();
        }
        let mut notice = match (result.stopped, result.moved.len()) {
            (false, 1) => "Moved 1 file to Archived originals.".to_owned(),
            (false, n) => format!("Moved {n} files to Archived originals."),
            (true, 1) => "Stopped after moving 1 file to Archived originals.".to_owned(),
            (true, n) => format!("Stopped after moving {n} files to Archived originals."),
        };
        // The first file kept for a reason of its own, else the first one not attempted.
        let first = result
            .kept
            .iter()
            .find(|(_, error)| error != mover::STOPPED)
            .or(result.kept.first());
        if let Some((path, error)) = first {
            notice.push_str(&format!(
                " {} stayed in Input, e.g. {}: {error}",
                match result.kept.len() {
                    1 => "1 file".to_owned(),
                    n => format!("{n} files"),
                },
                path.display()
            ));
        }
        let _ = self.send.send(Event::Notice(notice));
        if queue.is_none() {
            let (inventory, _) = crate::input::scan(&input)?;
            self.scanned(inventory, false)?;
        }
        Ok(())
    }
    /// The end of a move into Input (`Command::MoveIntoInput`): log it (`drop_move_finished`),
    /// tell the GUI (`MoveFinished`, then the notice) and scan Input again.
    fn finish_drop_move(&mut self, input: &Path, result: mover::Moved) -> Result<()> {
        const SHOWN: usize = 50;
        let kept: Vec<_> = result
            .kept
            .iter()
            .take(SHOWN)
            .map(|(path, error)| json!({"path":path,"error":error}))
            .collect();
        self.record(
            if result.kept.is_empty() {
                "INFO"
            } else {
                "WARN"
            },
            "drop_move_finished",
            None,
            json!({"input":input,"moved":result.moved.len(),
                "paths":&result.moved[..result.moved.len().min(SHOWN)],
                "kept":kept,"kept_count":result.kept.len(),
                "left":&result.left[..result.left.len().min(SHOWN)],"stopped":result.stopped}),
        )?;
        let _ = self.send.send(Event::MoveFinished {
            moved: result.moved.len(),
            kept: result.kept.len(),
            stopped: result.stopped,
        });
        let mut notice = match (result.stopped, result.moved.len()) {
            (false, 1) => "Moved 1 file into Input.".to_owned(),
            (false, n) => format!("Moved {n} files into Input."),
            (true, 1) => "Stopped after moving 1 file into Input.".to_owned(),
            (true, n) => format!("Stopped after moving {n} files into Input."),
        };
        // The first item kept for a reason of its own, else the first one not attempted.
        let first = result
            .kept
            .iter()
            .find(|(_, error)| error != mover::STOPPED)
            .or(result.kept.first());
        if let Some((path, error)) = first {
            notice.push_str(&match result.kept.len() {
                1 => " 1 item stayed where it was".to_owned(),
                n => format!(" {n} items stayed where they were"),
            });
            notice.push_str(&format!(", e.g. {}: {error}.", paths::display(path)));
        }
        match result.left.as_slice() {
            [] => {}
            [folder] => notice.push_str(&format!(
                " {} was moved only in part; the rest of it is still there.",
                paths::display(folder)
            )),
            folders => notice.push_str(&format!(
                " {} folders were moved only in part, e.g. {}; the rest of them is still there.",
                folders.len(),
                paths::display(&folders[0])
            )),
        }
        let _ = self.send.send(Event::Notice(notice));
        let (inventory, _) = crate::input::scan(input)?;
        self.scanned(inventory, false)?;
        Ok(())
    }
    /// Send a scan of Input. The listing in progress stops and the archives waiting are
    /// dropped, since the GUI builds a new tree; the cache keeps the archives of this scan
    /// that did not change (path, size, modified time), and their results follow the scan.
    fn scanned(&mut self, inventory: crate::input::Inventory, prompt: bool) -> Result<()> {
        self.stop_listing()?;
        let current: HashSet<&PathBuf> = inventory.archives.iter().map(|f| &f.path).collect();
        self.listing.cache.retain(|archive, (key, _)| {
            current.contains(&archive) && planner::fingerprint(archive).ok() == Some(*key)
        });
        let mut cached: Vec<(PathBuf, ListResult)> = self
            .listing
            .cache
            .iter()
            .map(|(archive, (_, result))| (archive.clone(), result.clone()))
            .collect();
        cached.sort_by(|a, b| a.0.cmp(&b.0));
        let _ = self.send.send(Event::InputScanned { inventory, prompt });
        for (archive, result) in cached {
            let _ = self.send.send(Event::ArchiveListed { archive, result });
        }
        Ok(())
    }
    /// Queue the archives of `Command::ListArchives`, or answer them at once: from the cache,
    /// or with why they cannot be listed (a compressed tar, a missing first volume).
    fn list_archives(
        &mut self,
        archives: Vec<PathBuf>,
        sevenzip: PathBuf,
        vault: PathBuf,
    ) -> Result<()> {
        let refused = if self.moving.is_some() {
            Some("Wait until the files have been moved before listing archives.")
        } else if !(self.active.is_empty()
            && self.pending_plan.is_none()
            && self.pending_tools.is_none()
            && self
                .session
                .as_ref()
                .is_none_or(|s| matches!(s.state, BatchState::Finished | BatchState::Stopped)))
        {
            Some("Close the current queue before listing archives.")
        } else {
            None
        };
        if let Some(reason) = refused {
            for archive in archives {
                let result = Err(Failure::new(ArchiveFailure::Stopped, reason));
                let _ = self.send.send(Event::ArchiveListed { archive, result });
            }
            let _ = self.send.send(Event::Error(reason.to_owned()));
            return Ok(());
        }
        self.listing.tool = sevenzip;
        self.listing.vault = vault;
        for archive in archives {
            if self.listing.holds(&archive) {
                continue;
            }
            let answer = match archive::format_of(&archive) {
                None => Some(Err(Failure::new(
                    ArchiveFailure::Other,
                    "This file is not an archive that can be listed.",
                ))),
                Some(format) if !format.lists_entries() => Some(Err(Failure::new(
                    ArchiveFailure::Other,
                    contents::INNER_TAR,
                ))),
                Some(_) => match archive::later_volume(&archive) {
                    Some(first) => Some(Err(Failure::new(
                        ArchiveFailure::Corrupt,
                        format!(
                            "The first volume {first} of this multi-volume archive is missing."
                        ),
                    ))),
                    None => match planner::fingerprint(&archive) {
                        Err(_) => Some(Err(Failure::new(
                            ArchiveFailure::Other,
                            "The archive changed or disappeared since the scan. Scan again.",
                        ))),
                        Ok(key) => self
                            .listing
                            .cache
                            .get(&archive)
                            .filter(|(cached, _)| *cached == key)
                            .map(|(_, result)| result.clone()),
                    },
                },
            };
            match answer {
                // From the cache: logged when it was listed.
                Some(Ok(contents)) => {
                    let result = Ok(contents);
                    let _ = self.send.send(Event::ArchiveListed { archive, result });
                }
                Some(Err(failure)) => {
                    let result = Err(failure);
                    self.record_listed(&archive, Attempted::default(), &result)?;
                    let _ = self.send.send(Event::ArchiveListed { archive, result });
                }
                None => self.listing.queue.push_back(archive),
            }
        }
        self.next_listing()
    }
    /// Start listing the next archive waiting, unless one is listed. The vault is read for
    /// each archive, so a password added meanwhile is tried; a password that opened this
    /// archive before goes first.
    fn next_listing(&mut self) -> Result<()> {
        while self.listing.running.is_none() {
            let Some(archive) = self.listing.queue.pop_front() else {
                self.listing.sent = None;
                return Ok(());
            };
            let (format, key) = match (archive::format_of(&archive), planner::fingerprint(&archive))
            {
                (Some(format), Ok(key)) => (format, key),
                _ => {
                    let result = Err(Failure::new(
                        ArchiveFailure::Other,
                        "The archive changed or disappeared since the scan. Scan again.",
                    ));
                    self.record_listed(&archive, Attempted::default(), &result)?;
                    let _ = self.send.send(Event::ArchiveListed { archive, result });
                    continue;
                }
            };
            let (vault, vault_error) = match vault::load(&self.listing.vault) {
                Ok(passwords) => (passwords, None),
                Err(error) => (Vec::new(), Some(format!("{error:#}"))),
            };
            let remembered = self.remembered.get(&(archive.clone(), key.0, key.1));
            let request = contents::Request {
                archive: archive.clone(),
                tool: self.listing.tool.clone(),
                attempts: archive::Attempts::new(format, &vault, remembered),
                vault: vault.len(),
                vault_error,
            };
            match contents::Running::start(self.archiver.lister(), request, self.wake.clone()) {
                Ok(running) => self.listing.running = Some((running, key)),
                Err(error) => {
                    let result = Err(Failure::new(ArchiveFailure::Other, format!("{error:#}")));
                    self.record_listed(&archive, Attempted::default(), &result)?;
                    let _ = self.send.send(Event::ArchiveListed { archive, result });
                }
            }
        }
        self.send_listing_progress();
        Ok(())
    }
    /// Send the running listing's attempt and the archives waiting, when they changed.
    fn send_listing_progress(&mut self) {
        let Some((running, _)) = &self.listing.running else {
            return;
        };
        let (attempt, total) = running.attempt();
        let queued = self.listing.queue.len();
        if self.listing.sent.as_ref().is_some_and(|sent| {
            sent.0 == running.archive() && (sent.1, sent.2, sent.3) == (attempt, total, queued)
        }) {
            return;
        }
        let archive = running.archive().to_owned();
        self.listing.sent = Some((archive.clone(), attempt, total, queued));
        let _ = self.send.send(Event::ArchiveListing {
            archive,
            attempt,
            total,
            queued,
        });
    }
    /// Send the running listing's progress; once its thread has ended, report it and start
    /// the next archive.
    fn collect_listing(&mut self) -> Result<()> {
        match &self.listing.running {
            None => return Ok(()),
            Some((running, _)) if !running.finished() => {
                self.send_listing_progress();
                return Ok(());
            }
            Some(_) => {}
        }
        self.finish_listing()?;
        self.next_listing()
    }
    /// Wait for the running listing's thread, then remember the password that listed
    /// encrypted headers (extraction tries it first), cache the result, log it
    /// (`archive_listed`) and send it.
    fn finish_listing(&mut self) -> Result<()> {
        let Some((running, key)) = self.listing.running.take() else {
            return Ok(());
        };
        let archive = running.archive().to_owned();
        let listed = running.join().unwrap_or_else(|error| contents::Listed {
            result: Err(Failure::new(ArchiveFailure::Other, format!("{error:#}"))),
            attempts: 0,
            total: 0,
            headers_encrypted: false,
            password: None,
        });
        let contents::Listed {
            result,
            attempts,
            total,
            headers_encrypted,
            password,
        } = listed;
        let remembered = password.is_some();
        if let Some(password) = password {
            self.remembered
                .insert((archive.clone(), key.0, key.1), password);
        }
        let result: ListResult = result.map(Arc::new);
        let attempted = Attempted {
            attempt: attempts,
            attempts: total,
            headers_encrypted,
            remembered,
        };
        self.record_listed(&archive, attempted, &result)?;
        if result
            .as_ref()
            .err()
            .is_none_or(|f| f.class == ArchiveFailure::Corrupt)
        {
            self.listing
                .cache
                .insert(archive.clone(), (key, result.clone()));
        }
        let _ = self.send.send(Event::ArchiveListed { archive, result });
        Ok(())
    }
    /// Stop the running listing, killing 7-Zip, and drop the archives waiting: each is
    /// answered as Stopped (the running one with its result, should it have ended first).
    fn stop_listing(&mut self) -> Result<()> {
        if let Some((running, _)) = &self.listing.running {
            running.stop();
            self.finish_listing()?;
        }
        for archive in std::mem::take(&mut self.listing.queue) {
            let result = Err(Failure::new(ArchiveFailure::Stopped, contents::STOPPED));
            let _ = self.send.send(Event::ArchiveListed { archive, result });
        }
        self.listing.sent = None;
        Ok(())
    }
    /// `archive_listed`: the attempt that ended it of all planned ("attempt k of N"), what it
    /// holds, or the failure's class and message. Never a password.
    fn record_listed(&self, archive: &Path, tried: Attempted, result: &ListResult) -> Result<()> {
        let mut data = json!({"archive":archive,"attempt":tried.attempt,"attempts":tried.attempts,
            "headers_encrypted":tried.headers_encrypted,"remembered":tried.remembered,
            "class":null});
        match result {
            Ok(contents) => {
                data["entries"] = json!(contents.entries.len());
                data["files"] = json!(contents.files);
                data["bytes"] = json!(contents.unpacked);
                data["images"] = json!(contents.images);
                data["videos"] = json!(contents.videos);
            }
            Err(failure) => {
                data["class"] = json!(failure.class);
                data["error"] = json!(failure.message);
            }
        }
        let level = match result {
            Err(failure) if failure.class != ArchiveFailure::Stopped => "WARN",
            _ => "INFO",
        };
        self.record(level, "archive_listed", None, data)
    }
    /// Collect the jobs in flight that ended, and send the progress of the others.
    fn collect(&mut self) -> Result<()> {
        self.collect_move()?;
        self.collect_inspection()?;
        self.collect_listing()?;
        let mut ended = Vec::new();
        let mut extracting = None;
        let mut at = 0;
        while at < self.active.len() {
            if self.active[at].1.done()? {
                ended.push(self.active.remove(at));
                continue;
            }
            let index = self.active[at].0;
            let Some(job) = self.session.as_ref().map(|s| &s.jobs[index]) else {
                return Ok(());
            };
            let process = &self.active[at].1;
            let progress = match job.kind {
                Kind::Video | Kind::Copy => process.progress(),
                Kind::Archive => {
                    archive::progress(&process.output()).map(|percent| VideoProgress {
                        task: 1,
                        tasks: 1,
                        percent,
                        fps: None,
                        avg_fps: None,
                        eta_seconds: None,
                    })
                }
                Kind::Image => None,
            };
            if let Some(progress) = progress
                && self.progress.get(&index) != Some(&progress)
            {
                self.progress.insert(index, progress);
                let _ = self.send.send(Event::Progress {
                    job: job.id,
                    progress,
                });
            }
            if job.kind == Kind::Archive {
                extracting = Some(index);
            }
            at += 1;
        }
        let before = self.session.as_ref().map(|s| s.state);
        for (index, process) in ended {
            self.progress.remove(&index);
            self.reserved.remove(&index);
            self.stall = None;
            let job = &self.session.as_ref().context("Missing session")?.jobs[index];
            self.note(exclusive(job));
            match job.kind {
                Kind::Archive => self.finish_archive(index, process)?,
                _ => self.finish_conversion(index, process)?,
            }
        }
        // The pause settled with the last of several jobs: the checkpoint has them all.
        if self.session.as_ref().map(|s| s.state) != before {
            self.note(true);
            self.save()?;
        }
        match extracting {
            Some(index) => self.watch_stall(index),
            None => Ok(()),
        }
    }
    /// Take a load sample every `SAMPLE_INTERVAL`, and let the controller adjust the limit
    /// while an Auto batch dispatches. Logs only a change of the limit.
    fn sample_load(&mut self) -> Result<()> {
        if self.sampled.is_some_and(|t| t.elapsed() < SAMPLE_INTERVAL) {
            return Ok(());
        }
        self.sampled = Some(Instant::now());
        let Some(load) = self.sampler.sample() else {
            return Ok(());
        };
        self.load = Some(load);
        let auto = self.dispatching
            && self.session.as_ref().is_some_and(|s| {
                s.state == BatchState::Running && s.config.parallel == Parallel::Auto
            });
        if auto && let Some(decision) = self.controller.update(load) {
            self.record_limit(&decision)?;
        }
        Ok(())
    }
    fn record_limit(&self, decision: &parallel::Decision) -> Result<()> {
        let _ = self.send.send(Event::Parallel {
            limit: decision.to,
            auto: true,
        });
        let load = decision.load;
        let percent = |share: f64| (share * 1000.0).round() / 10.0;
        self.record(
            "INFO",
            "parallel_limit_changed",
            None,
            json!({"mode":"Auto","from":decision.from,"to":decision.to,"reason":decision.reason.name(),
                "other_load_percent":load.map(|l| percent((l.system - l.own).max(0.0))),
                "system_percent":load.map(|l| percent(l.system)),"own_percent":load.map(|l| percent(l.own)),
                "available_memory_mb":load.map(|l| l.available_memory >> 20),
                "cores":self.cores,"max":self.controller.max(),"in_flight":self.active.len()}),
        )
    }
    /// How many image and copy jobs may run now.
    fn limit(&self) -> usize {
        match self.session.as_ref().map(|s| s.config.parallel) {
            Some(Parallel::Fixed(n)) => usize::from(n.max(1)),
            _ => self.controller.limit(),
        }
    }
    /// A running batch: start pending jobs in plan order. Image and copy jobs run side by
    /// side up to the limit and the memory budget; a video or an archive waits until nothing
    /// runs and then runs alone. Nothing pending and nothing running
    /// moves on to the planning of the extracted files or to Finalizing.
    fn dispatch(&mut self) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        if !s.jobs.iter().any(|j| j.state == JobState::Pending) {
            if !self.active.is_empty() {
                return Ok(()); // The last jobs in flight finish first.
            }
            self.dispatching = false;
            if s.extracting {
                return self.finish_extraction();
            }
            let s = self.session.as_mut().context("Missing session")?;
            s.state = BatchState::Finalizing;
            self.save()?;
            self.note(true);
            return Ok(());
        }
        self.look_ahead();
        loop {
            // A command that arrived meanwhile goes first: a Pause stops the next start.
            if self.command_waiting() {
                self.stats.yielded += 1;
                self.again = true;
                break;
            }
            let s = self.session.as_ref().context("Missing session")?;
            if s.state != BatchState::Running {
                break; // A failed archive start can end the run.
            }
            let Some(index) = s.jobs.iter().position(|j| j.state == JobState::Pending) else {
                break;
            };
            let job = &s.jobs[index];
            let alone = exclusive(job);
            if alone && !self.active.is_empty() {
                break; // Drain the jobs in flight first.
            }
            let estimate = if alone {
                0
            } else {
                if self.active.iter().any(|(i, _)| exclusive(&s.jobs[*i])) {
                    break;
                }
                if self.dispatching && self.active.len() >= self.limit() {
                    break;
                }
                let estimate = match job.kind {
                    Kind::Copy => parallel::COPY_ESTIMATE,
                    _ => match self.prober.estimate(job) {
                        Some(estimate) => estimate,
                        None => {
                            // The prober wakes the loop once the header is read.
                            self.prober.request(job);
                            self.stats.estimate_waits += 1;
                            break;
                        }
                    },
                };
                if !self.active.is_empty() {
                    let reserved = self.reserved.values().sum();
                    let memory = self.sampler.memory();
                    if !parallel::fits(estimate, reserved, memory) {
                        if !self.memory_wait {
                            self.memory_wait = true;
                            let data = json!({"estimate_mb":estimate>>20,"reserved_mb":reserved>>20,
                                "available_memory_mb":memory.map(|m| m.0>>20),"in_flight":self.active.len()});
                            self.record("INFO", "parallel_memory_wait", Some(job.id), data)?;
                        }
                        break;
                    }
                }
                self.memory_wait = false;
                estimate
            };
            // Once per run, not per dispatch: on a hard disk busy with the jobs in flight
            // these few file system calls took up to 800 ms. Each job's own staging folder is
            // still created before it starts (`prepare_job`), and publication checks the
            // output folder again.
            if !self.dispatching {
                Self::check_working_folder(s)?;
                workspace::create(s)?;
                self.begin_run()?;
                if !alone && self.active.len() >= self.limit() {
                    break;
                }
            }
            if alone {
                self.start_alone(index)?;
                break;
            }
            let start = Instant::now();
            self.start_file(index, estimate)?;
            let took = start.elapsed();
            self.stats.starts += 1;
            self.stats.start_total += took;
            self.stats.start_max = self.stats.start_max.max(took);
            self.note(false);
            let s = self.session.as_ref().context("Missing session")?;
            if s.jobs[index].state != JobState::Running {
                self.save_later()?; // Completed or failed at its start.
            }
        }
        self.peak = self.peak.max(self.active.len());
        Ok(())
    }

    fn check_working_folder(s: &Session) -> Result<()> {
        if let Some(setup) = &s.archive_setup {
            ensure!(
                s.config.input.canonicalize()? == s.config.input
                    && setup.archived_originals.canonicalize()? == setup.archived_originals,
                "Input or Archived originals changed. Restore the folder before resuming."
            );
        } else {
            ensure!(
                s.config.output.is_dir(),
                "Output folder no longer exists or is not a folder. Edit setup and scan again to confirm folder creation."
            );
        }
        Ok(())
    }
    /// Ask the prober for the estimates of the next pending images in plan order, about two
    /// rounds of the limit ahead, so they are read by the time a slot is free.
    fn look_ahead(&mut self) {
        let ahead = (2 * self.limit()).clamp(4, 32);
        let Some(s) = &self.session else {
            return;
        };
        let next: Vec<&Job> = s
            .jobs
            .iter()
            .filter(|j| j.state == JobState::Pending && j.kind == Kind::Image && !exclusive(j))
            .take(ahead)
            .collect();
        for job in next {
            self.prober.request(job);
        }
    }
    /// Take the commands queued now into the inbox (Wakes are only counted) and say whether
    /// one waits. Called between two job starts and two published files. At most `DRAIN`
    /// at a time, so a sender that never stops cannot keep the loop here.
    fn command_waiting(&mut self) -> bool {
        const DRAIN: usize = 1024;
        for _ in 0..DRAIN {
            let Ok(envelope) = self.receive.try_recv() else {
                break;
            };
            if matches!(envelope.command, Command::Wake) {
                self.stats.wakes += 1;
            } else {
                self.inbox.push_back(envelope);
            }
        }
        !self.inbox.is_empty()
    }
    /// The first dispatch of a run (Start, Resume, a retry): log the workspace and take the
    /// limit from the load measured since the previous sample.
    fn begin_run(&mut self) -> Result<()> {
        self.dispatching = true;
        self.peak = 0;
        let s = self.session.as_ref().context("Missing session")?;
        let (id, workspace) = (s.id, workspace::session_root(s));
        let parallel = s.config.parallel;
        if let Some(log) = &self.log {
            log.event(
                "INFO",
                "workspace_ready",
                Some(id),
                None,
                json!({"workspace":workspace}),
            )?;
        }
        match parallel {
            Parallel::Auto => {
                if let Some(load) = self.sampler.sample() {
                    self.load = Some(load);
                }
                self.sampled = Some(Instant::now());
                let decision = self.controller.start(self.load);
                self.record_limit(&decision)
            }
            Parallel::Fixed(n) => {
                let _ = self.send.send(Event::Parallel {
                    limit: usize::from(n.max(1)),
                    auto: false,
                });
                self.record(
                "INFO",
                "parallel_limit_changed",
                None,
                json!({"mode":"Fixed","from":null,"to":n.max(1),"reason":"fixed","cores":self.cores}),
                )
            }
        }
    }
    /// Start an archive or a video (or restore a kept encode's date), which runs alone.
    /// Checkpointed at once.
    fn start_alone(&mut self, index: usize) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        if s.jobs[index].kind == Kind::Archive {
            if s.archive_setup.is_some() && crate::input::has_receipt(&s.jobs[index].staging)? {
                match crate::input::commit_archive(s, index, None) {
                    Ok(()) => {
                        let job =
                            &mut self.session.as_mut().context("Missing session")?.jobs[index];
                        job.state = JobState::Completed;
                        job.failure = None;
                    }
                    Err(error) => self.fail_archive(
                        index,
                        Failure::new(
                            crate::model::ArchiveFailure::Other,
                            format!("Cannot finish archiving the originals: {error:#}"),
                        ),
                        None,
                        "",
                    )?,
                }
            } else {
                match self.start_archive(index)? {
                    Ok(process) => {
                        let s = self.session.as_mut().context("Missing session")?;
                        s.jobs[index].state = JobState::Running;
                        self.active.push((index, process));
                        self.started = Some(Instant::now());
                        self.stall = None;
                    }
                    Err(failure) => self.fail_archive(index, failure, None, "")?,
                }
            }
        } else {
            self.start_file(index, 0)?;
        }
        self.note(true);
        self.save()
    }
    /// Start a video, image or copy job: Running, or Completed when its output was published
    /// before a crash, or Failed when it cannot start. A kept encode only gets its date back
    /// (`restore`), which ends before this returns.
    fn start_file(&mut self, index: usize, estimate: u64) -> Result<()> {
        if let Some(s) = &self.session {
            self.prober.forget(s.jobs[index].id);
        }
        let result = self.start_job(index);
        let in_flight = self.active.len() + usize::from(matches!(result, Ok(Start::Running(_))));
        let s = self.session.as_mut().context("Missing session")?;
        let job = &mut s.jobs[index];
        match result {
            Ok(Start::Running(process)) => {
                if let Some(log) = &self.log
                    && job.step == Step::Convert
                {
                    log.event("INFO","job_started",Some(s.id),Some(job.id),json!({"converter_pid":process.id(),"input":job.input,"staging":job.staging,"output":job.output,"kind":job.kind,
                    "executable":match job.kind { Kind::Video => Some(&s.config.handbrake), Kind::Image | Kind::Copy | Kind::Archive => None },
                    "bytes":job.source_size,"in_flight":in_flight,"estimate_mb":estimate>>20}))?;
                }
                job.state = JobState::Running;
                self.active.push((index, process));
                if estimate > 0 {
                    self.reserved.insert(index, estimate);
                }
            }
            Ok(Start::Published) => job.state = JobState::Completed,
            Ok(Start::Restore) => {
                job.state = JobState::Running;
                self.restore(index)?;
            }
            // The kept encode could not be checked: it stays for the next retry.
            Err(error) if job.step == Step::Metadata => {
                self.fail_restore(index, Problem::Io, &format!("{error:#}"))?
            }
            Err(error) => {
                if let Some(log) = &self.log {
                    log.event(
                        "ERROR",
                        "job_start_failed",
                        Some(s.id),
                        Some(job.id),
                        json!({"input":job.input,"error":format!("{error:#}")}),
                    )?;
                }
                job.state = JobState::Failed(
                    if job.kind == Kind::Video && archive::tool_missing(&error) {
                        HANDBRAKE_NOT_SET_UP.to_owned()
                    } else {
                        format!("{error:#}")
                    },
                );
            }
        }
        Ok(())
    }
    /// Publish staged files, then the empty folders, for up to `finalize_slice`, then hand
    /// back to the loop for commands (`again`). A published file is checkpointed within
    /// `save_interval`; its staging hard link is removed only after that write. With
    /// nothing left the batch finishes.
    fn finalize(&mut self) -> Result<()> {
        let slice = Instant::now() + self.finalize_slice;
        loop {
            let s = self.session.as_mut().context("Missing session")?;
            if let Some(index) = s.jobs.iter().position(|j| j.state == JobState::Staged) {
                let job = &mut s.jobs[index];
                if let Some(log) = &self.log {
                    log.event(
                        "INFO",
                        "output_publish_started",
                        Some(s.id),
                        Some(job.id),
                        json!({"staging":job.staging,"output":job.output,"state":s.state}),
                    )?;
                }
                // Before the hard link, so the output gets the time without being touched.
                // Copies always keep it, as legacy `copy2` did; the copy already set it once.
                let keep = s.config.keep_modified_time || job.kind == Kind::Copy;
                if keep
                    && !job.output.exists()
                    && let Err(error) = keep_modified_time(job)
                {
                    let message = format!("{error:#}");
                    if let Some(log) = &self.log {
                        log.event(
                            "WARN",
                            "modified_time_failed",
                            Some(s.id),
                            Some(job.id),
                            json!({"staging":job.staging,"output":job.output,"error":message}),
                        )?;
                    }
                    let _ = self.send.send(Event::Notice(format!(
                        "{} is published, but without its original modified time: {message}",
                        job.output.display()
                    )));
                }
                if let Err(error) = publish_output(job, &s.config.output) {
                    s.state = BatchState::Paused;
                    self.save()?;
                    self.note(true);
                    return Err(error); // Keep converted data for a finalization retry.
                }
                job.state = JobState::Completed;
                job.output_size = fs::metadata(&job.output).map(|m| m.len()).ok();
                let data = json!({"staging":job.staging,"output":job.output,
                    "keep_modified_time":keep,"kind":job.kind,"bytes":job.output_size});
                let job_id = job.id;
                self.unlink.borrow_mut().push(job.staging.clone());
                self.record("INFO", "output_published", Some(job_id), data)?;
                self.save_later()?;
                self.note(false);
            } else if let Some(folder) = s.folders.first().cloned() {
                // Empty folders of a copy-only batch, after the files.
                let existed = folder.is_dir();
                if let Err(error) = publish_folder(&folder, &s.config.output) {
                    s.state = BatchState::Paused;
                    self.save()?;
                    self.note(true);
                    return Err(error);
                }
                s.folders.remove(0);
                let data = json!({"folder":folder,"existed":existed,"left":s.folders.len()});
                self.record("INFO", "folder_published", None, data)?;
                self.save_later()?;
                self.note(false);
            } else {
                s.state = BatchState::Finished;
                self.save()?;
                let finished = self.session.as_ref().context("Missing session")?;
                // Kept only while Retry failed can still run something: failed files and
                // failed archives, which can be extracted again after the batch finished too.
                let retained = finished.retryable() > 0;
                if !retained {
                    cleanup_workspace(&self.log, finished)?;
                }
                let sizes = finished.sizes().unwrap_or_default();
                self.record("INFO","batch_finished",None,json!({"completed":finished.completed(),"failed":finished.failed(),"workspace_retained":retained,
                    "measured_files":sizes.files,"input_bytes":sizes.input,"output_bytes":sizes.output}))?;
                // Writes the completion marker first, a checkpoint the stats count.
                self.notify_completion()?;
                self.record_checkpoint_stats()?;
                self.note(true);
                return Ok(());
            }
            if Instant::now() >= slice {
                self.again = true;
                return Ok(());
            }
            if self.command_waiting() {
                self.stats.yielded += 1;
                self.again = true;
                return Ok(());
            }
        }
    }
    fn run(mut self) {
        let directory = self
            .checkpoint
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .join("logs");
        match Log::open(&directory) {
            Ok(log) => self.log = Some(log),
            Err(error) => {
                let _ = self.send.send(Event::Error(format!(
                    "Cannot start diagnostic logging: {error:#}"
                )));
                return;
            }
        }
        let executable = std::env::current_exe().ok();
        let metadata = executable.as_ref().and_then(|p| fs::metadata(p).ok());
        let modified = metadata
            .as_ref()
            .and_then(|m| m.modified().ok())
            .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339());
        let _ = self.record(
            "INFO",
            "engine_started",
            None,
            json!({"checkpoint":self.checkpoint,"log_dir":directory,"executable":executable,"executable_bytes":metadata.map(|m|m.len()),"executable_modified_utc":modified}),
        );
        let _lease = match session::lock(&self.checkpoint) {
            Ok(guard) => guard,
            Err(error) => {
                let message = format!("{error:#}");
                let _ = self.record(
                    "ERROR",
                    "engine_lock_failed",
                    None,
                    json!({"error":message}),
                );
                let _ = self.send.send(Event::Error(message.clone()));
                while let Ok(Envelope { command, .. }) = self.receive.recv() {
                    if matches!(command, Command::Shutdown) {
                        break;
                    }
                    if matches!(command, Command::Log { .. } | Command::Wake) {
                        continue;
                    }
                    // Not counted, as in the loop below.
                    if matches!(command, Command::ListArchives { .. } | Command::StopListing) {
                        let _ = self.send.send(Event::Error(message.clone()));
                        continue;
                    }
                    let _ = self.send.send(Event::Error(message.clone()));
                    self.handled += 1;
                    let _ = self.send.send(Event::Handled(self.handled));
                }
                let _ = self.send.send(Event::Closed);
                return;
            }
        };
        let (reports, receive_reports) = mpsc::channel();
        self.audio = Some(sound::Player::spawn(move |report| {
            let _ = reports.send(report);
        }));
        self.audio_reports = Some(receive_reports);
        if let Err(error) = self.restore_shutdown() {
            let _ = self.send.send(Event::Error(format!(
                "Cannot restore the scheduled shutdown: {error:#}"
            )));
        }
        // The baseline of the first load sample, so a batch started soon after has one.
        let _ = self.sampler.sample();
        self.sampled = Some(Instant::now());
        'run: loop {
            // Copy and image workers and the prober wake the loop (`Command::Wake`); processes
            // and progress are polled. More work ready at once does not wait at all.
            let wait = if self.again || !self.inbox.is_empty() {
                Duration::ZERO
            } else {
                Duration::from_millis(50)
            };
            match self.receive.recv_timeout(wait) {
                Ok(envelope) => self.inbox.push_back(envelope),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if self.inbox.is_empty() {
                        let _ = self.stop();
                        break;
                    }
                }
            }
            // Every queued command before the next tick, in the order sent; Wakes only
            // wake the loop.
            self.command_waiting();
            while let Some(Envelope { command, sent }) = self.inbox.pop_front() {
                if matches!(command, Command::Wake) {
                    self.stats.wakes += 1;
                    continue;
                }
                let counted = !matches!(
                    command,
                    Command::Log { .. } | Command::ListArchives { .. } | Command::StopListing
                );
                self.waited = Some(sent.elapsed());
                let close = match self.command(command) {
                    Ok(close) => close,
                    Err(error) => {
                        let _ = self.record(
                            "ERROR",
                            "engine_error",
                            None,
                            json!({"error":format!("{error:#}"),"source":"command"}),
                        );
                        let _ = self.stop();
                        let _ = self.send.send(Event::Error(format!("{error:#}")));
                        false
                    }
                };
                if counted {
                    self.handled += 1;
                    let _ = self.send.send(Event::Handled(self.handled));
                }
                if close {
                    break 'run;
                }
            }
            if let Err(error) = self.poll_audio() {
                let _ = self
                    .send
                    .send(Event::Error(format!("Sound diagnostics failed: {error:#}")));
            }
            if let Err(error) = self.tick() {
                let _ = self.record(
                    "ERROR",
                    "engine_error",
                    None,
                    json!({"error":format!("{error:#}"),"source":"tick"}),
                );
                // A checkpoint/IO failure halts scheduling; never silently continue. `stop`
                // publishes; when it fails too, still show what the engine holds now (a
                // finished job's snapshot may have waited for the next job's dispatch).
                if self.stop().is_err() {
                    self.publish();
                }
                let _ = self.send.send(Event::Error(format!("{error:#}")));
            }
        }
        let _ = self.send.send(Event::Closed);
    }
}

/// Back to the state right after the scan, once the extracted files are gone: every archive
/// is pending again (a set without its first volume fails again when dispatched) and the
/// planned files are dropped. Without archives this changes nothing.
/// The real scan-time HandBrakeCLI check.
fn check_handbrake(path: &Path) -> Result<String> {
    tools::check(Tool::HandBrake, path)
}

/// The videos in the source of an Auto-extract scan, which plans its files only after the
/// extraction: the ones HandBrakeCLI will convert, counted for the scan-time check.
fn source_videos(config: &Config) -> usize {
    if !config.convert {
        return 0;
    }
    walkdir::WalkDir::new(&config.input)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file() && media_kind(e.path()) == Some(Kind::Video))
        .count()
}

/// Plan the pending jobs that need `tool` as Failed, for a batch that goes on without it.
/// Returns how many.
fn plan_without(s: &mut Session, tool: Tool) -> usize {
    let mut count = 0;
    for job in s.jobs.iter_mut().filter(|j| j.state == JobState::Pending) {
        match (tool, job.kind) {
            (Tool::HandBrake, Kind::Video) => {
                job.state = JobState::Failed(HANDBRAKE_NOT_SET_UP.into());
            }
            (Tool::SevenZip, Kind::Archive) => {
                job.state = JobState::Failed(SEVENZIP_NOT_SET_UP.into());
                job.failure = Some(crate::model::ArchiveFailure::ToolMissing);
            }
            _ => continue,
        }
        count += 1;
    }
    count
}

fn reset_extraction(s: &mut Session) {
    if s.archives().next().is_none() {
        return;
    }
    s.jobs.retain(|j| j.kind == Kind::Archive);
    for job in &mut s.jobs {
        job.state = JobState::Pending;
        job.failure = None;
    }
    s.folders.clear();
    s.skipped.clear();
    s.extracting = true;
}

fn cleanup_workspace(log: &Option<Log>, s: &Session) -> Result<()> {
    let path = workspace::session_root(s);
    if let Some(log) = log {
        log.event(
            "INFO",
            "cleanup_started",
            Some(s.id),
            None,
            json!({"workspace":path}),
        )?;
    }
    let result = workspace::cleanup(s);
    if let Some(log) = log {
        log.event(
            if result.is_ok() { "INFO" } else { "ERROR" },
            if result.is_ok() {
                "cleanup_finished"
            } else {
                "cleanup_failed"
            },
            Some(s.id),
            None,
            json!({"workspace":path,"error":result.as_ref().err().map(|e|format!("{e:#}"))}),
        )?;
    }
    result
}

/// A video (its encode or the restore of its date) or an archive: it runs with no other job.
fn exclusive(job: &Job) -> bool {
    matches!(job.kind, Kind::Video | Kind::Archive)
}

/// What `Actor::start_job` did with a pending job.
enum Start {
    /// A converter process or worker thread runs it.
    Running(Conversion),
    /// Its output was published before a crash.
    Published,
    /// Its encode is kept and usable: only the date restore is left.
    Restore,
}

/// Estimated memory of an image or copy job, for the memory budget. An image whose header
/// cannot be read is counted by its file size; its conversion fails quickly anyway.
fn estimate(job: &Job) -> u64 {
    match job.kind {
        Kind::Copy => parallel::COPY_ESTIMATE,
        _ => crate::image_convert::probe(&job.input).map_or(job.source_size + (16 << 20), |h| {
            crate::image_convert::memory_estimate(job.source_size, &h)
        }),
    }
}

fn prepare_job(job: &Job) -> Result<bool> {
    ensure!(
        planner::fingerprint(&job.input)? == (job.source_size, job.source_modified),
        "Source changed since planning: {}",
        job.input.display()
    );
    if job.output.exists() {
        ensure!(
            job.staging.exists() && same_file::is_same_file(&job.staging, &job.output)?,
            "Output already exists: {}",
            job.output.display()
        );
        return Ok(true);
    }
    if job.step == Step::Metadata {
        return Ok(false); // The staged encode is kept for the date restore.
    }
    if job.staging.exists() {
        fs::remove_file(&job.staging)?;
    }
    fs::create_dir_all(job.staging.parent().context("Missing staging parent")?)?;
    Ok(false)
}

/// Give the output of the image job at `index` the extension its staged file needs
/// (`image_convert::Outcome::extension`). The planner names every image `.jpg`, since only
/// decoding shows whether its transparency is used. The new name is checked as the plan
/// checked the old one: against the outputs of the session's other jobs (case-insensitive,
/// as Windows compares names) and against what the output folder holds now. A clash fails
/// this job only; publication still links without overwriting anything.
fn set_output_extension(s: &mut Session, index: usize, extension: &str) -> Result<()> {
    let planned = &s.jobs[index].output;
    if planned
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(extension))
    {
        return Ok(());
    }
    let output = planned.with_extension(extension);
    let name = output.to_string_lossy().to_lowercase();
    ensure!(
        !s.jobs.iter().enumerate().any(|(other, job)| other != index
            && job.kind != Kind::Archive
            && job.output.to_string_lossy().to_lowercase() == name),
        "Output name collision: {} keeps its transparency as .{extension}, but another file is published under that name. Rename one of them and scan again.",
        paths::display(&output)
    );
    paths::check_destination(&s.config.output, &output)?;
    s.jobs[index].output = output;
    Ok(())
}

/// Give the staged file the source's modified time. Publishing hard-links the same file,
/// so the output carries that time from its first appearance.
fn keep_modified_time(job: &Job) -> Result<()> {
    let time = job.source_time()?;
    fs::OpenOptions::new()
        .write(true)
        .open(&job.staging)
        .and_then(|file| file.set_modified(time))
        .context("Cannot set the modified time")
}

/// Create one empty folder of a copy-only batch. A folder that exists is kept as it is.
fn publish_folder(folder: &std::path::Path, root: &std::path::Path) -> Result<()> {
    ensure!(
        root.is_dir() && root.canonicalize()? == root,
        "Output folder was removed or redirected. Restore the reviewed folder before resuming."
    );
    paths::check_folder(root, folder)?;
    fs::create_dir_all(folder).context("Cannot create an empty output folder")?;
    ensure!(
        folder.canonicalize()?.starts_with(root),
        "Output subfolder was redirected outside the reviewed output folder"
    );
    Ok(())
}

fn publish_output(job: &Job, root: &std::path::Path) -> Result<()> {
    ensure!(
        root.is_dir() && root.canonicalize()? == root,
        "Output folder was removed or redirected. Restore the reviewed folder before resuming."
    );
    if job.output.exists() {
        ensure!(
            job.staging.exists() && same_file::is_same_file(&job.staging, &job.output)?,
            "Output already exists: {}",
            job.output.display()
        );
        return Ok(());
    }
    paths::check_destination(root, &job.output)?;
    ensure!(
        job.kind == Kind::Copy || fs::metadata(&job.staging)?.len() > 0,
        "Converter produced an empty file"
    );
    fs::OpenOptions::new()
        .write(true)
        .open(&job.staging)?
        .sync_all()?;
    fs::create_dir_all(job.output.parent().context("Missing output parent")?)?;
    ensure!(
        job.output
            .parent()
            .context("Missing output parent")?
            .canonicalize()?
            .starts_with(root),
        "Output subfolder was redirected outside the reviewed output folder"
    );
    // Same-volume hard link atomically publishes without overwriting another file.
    fs::hard_link(&job.staging, &job.output).context(
        "Cannot publish output without overwriting; output volume must support hard links",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    /// What the fake `shutdown /a` reports.
    #[derive(Clone, Copy)]
    enum AbortFixture {
        Cancelled,
        NothingPending,
        Fails,
    }
    /// Records shutdown requests instead of running `shutdown.exe`, with a settable clock.
    #[derive(Clone)]
    struct FakePower {
        calls: Arc<Mutex<Vec<String>>>,
        fail_schedule: bool,
        abort: AbortFixture,
        now: Arc<Mutex<SystemTime>>,
        boot: SystemTime,
    }
    impl Default for FakePower {
        fn default() -> Self {
            Self {
                calls: Arc::default(),
                fail_schedule: false,
                abort: AbortFixture::Cancelled,
                now: Arc::new(Mutex::new(at(1_000_000))),
                boot: at(500_000),
            }
        }
    }
    impl FakePower {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn advance(&self, seconds: u64) {
            *self.now.lock().unwrap() += Duration::from_secs(seconds);
        }
    }
    impl Power for FakePower {
        fn schedule(&mut self, seconds: u32) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("schedule {seconds}"));
            ensure!(!self.fail_schedule, "fixture schedule failure");
            Ok(())
        }
        fn abort(&mut self) -> Result<Abort> {
            self.calls.lock().unwrap().push("abort".into());
            match self.abort {
                AbortFixture::Cancelled => Ok(Abort::Cancelled),
                AbortFixture::NothingPending => Ok(Abort::NothingPending),
                AbortFixture::Fails => anyhow::bail!("fixture abort failure"),
            }
        }
        fn now(&self) -> SystemTime {
            *self.now.lock().unwrap()
        }
        fn boot_time(&self) -> Result<SystemTime> {
            Ok(self.boot)
        }
    }
    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }
    /// Load samples the test hands out one per call, and the free memory it reports.
    #[derive(Clone, Default)]
    struct FakeSampler {
        loads: Arc<Mutex<Vec<parallel::Load>>>,
        memory: Arc<Mutex<Option<(u64, u64)>>>,
    }
    impl parallel::Sampler for FakeSampler {
        fn sample(&mut self) -> Option<parallel::Load> {
            let mut loads = self.loads.lock().unwrap();
            (!loads.is_empty()).then(|| loads.remove(0))
        }
        fn memory(&mut self) -> Option<(u64, u64)> {
            *self.memory.lock().unwrap()
        }
    }
    fn actor(root: &std::path::Path) -> Actor {
        actor_with(root, FakePower::default()).0
    }
    fn actor_with(root: &std::path::Path, power: FakePower) -> (Actor, Receiver<Event>) {
        let (_, receive) = mpsc::channel();
        let (send, events) = mpsc::channel();
        let actor = Actor {
            checkpoint: root.join("session.json"),
            receive,
            send,
            session: None,
            active: Vec::new(),
            progress: HashMap::new(),
            reserved: HashMap::new(),
            wake: None,
            woken: Arc::default(),
            inbox: VecDeque::new(),
            handled: 0,
            prober: Prober::inline(),
            checkpoints: RefCell::default(),
            unlink: RefCell::default(),
            // Every change is written at once, as the tests read the checkpoint after each
            // step; the throttle has tests of its own.
            save_interval: Duration::ZERO,
            snapshot_interval: Duration::ZERO,
            finalize_slice: FINALIZE_SLICE,
            snapshot: Default::default(),
            snapshot_due: Default::default(),
            urgent: Default::default(),
            sampler: Box::new(FakeSampler::default()),
            sampled: None,
            load: None,
            controller: parallel::Controller::new(12, 11),
            cores: 12,
            dispatching: false,
            memory_wait: false,
            peak: 0,
            again: false,
            log: None,
            pending_plan: None,
            pending_tools: None,
            // Every HandBrakeCLI passes unless a test says otherwise.
            handbrake_check: |_| Ok("1.11.2".into()),
            handbrake_checked: HashMap::new(),
            audio: None,
            audio_reports: None,
            power: Box::new(power),
            media: Box::new(FakeMedia::default()),
            archiver: Box::new(FakeArchiver::default()),
            started: None,
            stall: None,
            stall_timeout: archive::STALL_TIMEOUT,
            shutdown: None,
            extraction: None,
            remembered: HashMap::new(),
            moving: None,
            dropping: None,
            listing: Listings::default(),
            waited: None,
            stats: LoopStats::default(),
        };
        (actor, events)
    }
    /// A paused batch whose only job is converted and waiting for finalization.
    fn staged(root: &std::path::Path, shutdown: ShutdownSettings) -> Session {
        let mut s = planned(root);
        workspace::create(&s).unwrap();
        fs::write(&s.jobs[0].staging, b"converted").unwrap();
        s.jobs[0].state = JobState::Staged;
        s.state = BatchState::Paused;
        s.config.shutdown = shutdown;
        s
    }
    const SHUTDOWN: ShutdownSettings = ShutdownSettings {
        enabled: true,
        delay_minutes: 2,
    };
    fn run_until_settled(a: &mut Actor) {
        for _ in 0..4 {
            a.tick().unwrap();
            // A worker thread may not have ended yet: wait for it like the loop does.
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !a.active.is_empty() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
                a.tick().unwrap();
            }
        }
    }
    fn records(root: &std::path::Path, event: &str) -> Vec<serde_json::Value> {
        fs::read_dir(root.join("logs"))
            .unwrap()
            .flat_map(|f| {
                fs::read_to_string(f.unwrap().path())
                    .unwrap()
                    .lines()
                    .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
                    .collect::<Vec<_>>()
            })
            .filter(|r| r["event"] == event)
            .collect()
    }
    fn planned(root: &std::path::Path) -> Session {
        let input = root.join("in");
        fs::create_dir(&input).unwrap();
        fs::write(input.join("a.png"), b"fixture").unwrap();
        fs::create_dir_all(root.join("out")).unwrap();
        planner::plan(config(root)).unwrap()
    }
    fn config(root: &std::path::Path) -> Config {
        Config {
            input: root.join("in"),
            output: root.join("out"),
            handbrake: "does-not-exist".into(),
            sevenzip: "7z".into(),
            vault: root.join("vault.json"),
            preset: "".into(),
            convert: true,
            quality: 85,
            resolution: [2000, 2000],
            auto_extract: false,
            reorganize: false,
            rename: false,
            keep_modified_time: false,
            sound: SoundSettings::silent(),
            shutdown: ShutdownSettings::default(),
            // The tests below assume one job at a time; parallel tests set their own.
            parallel: Parallel::Fixed(1),
        }
    }
    #[test]
    fn missing_output_no_cancels_without_creation_and_yes_prepares_queue() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let config = planned(root.path()).config;
        fs::remove_dir(&config.output).unwrap();
        a.command(Command::Plan(config.clone())).unwrap();
        assert!(a.session.is_none());
        assert!(!config.output.exists());
        assert!(!a.checkpoint.exists());
        let id = a.pending_plan.as_ref().unwrap().0;
        a.command(Command::ConfirmPlan {
            request_id: id,
            accepted: false,
        })
        .unwrap();
        assert!(a.pending_plan.is_none());
        assert!(!config.output.exists());
        assert!(!a.checkpoint.exists());
        a.command(Command::Plan(config.clone())).unwrap();
        let id = a.pending_plan.as_ref().unwrap().0;
        a.command(Command::ConfirmPlan {
            request_id: id,
            accepted: true,
        })
        .unwrap();
        assert!(config.output.is_dir());
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Ready);
        assert!(a.active.is_empty()); // Confirmation scans only; it does not start a converter.
    }
    #[test]
    fn changed_output_requires_a_fresh_confirmation() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let config = planned(root.path()).config;
        fs::remove_dir(&config.output).unwrap();
        a.command(Command::Plan(config.clone())).unwrap();
        let first = a.pending_plan.as_ref().unwrap().0;
        fs::create_dir(&config.output).unwrap();
        fs::write(config.output.join("keep.txt"), b"existing").unwrap();
        a.command(Command::ConfirmPlan {
            request_id: first,
            accepted: true,
        })
        .unwrap();
        let second = a.pending_plan.as_ref().unwrap().0;
        assert_ne!(first, second);
        assert!(a.pending_plan.as_ref().unwrap().2.nonempty_output);
        assert!(a.session.is_none());
        assert!(
            a.command(Command::ConfirmPlan {
                request_id: first,
                accepted: true
            })
            .is_err()
        );
        assert_eq!(
            fs::read(config.output.join("keep.txt")).unwrap(),
            b"existing"
        );
        a.command(Command::ConfirmPlan {
            request_id: second,
            accepted: false,
        })
        .unwrap();
    }
    #[test]
    fn completion_sound_is_claimed_once_and_not_replayed_after_restore() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let mut s = planned(root.path());
        workspace::create(&s).unwrap();
        fs::write(&s.jobs[0].staging, b"converted").unwrap();
        s.jobs[0].state = JobState::Staged;
        s.state = BatchState::Paused;
        s.config.sound = SoundSettings {
            enabled: true,
            repeats: 2,
        };
        a.session = Some(s);
        let (played, received) = mpsc::channel();
        a.audio = Some(sound::Player::with_backend(
            move || {
                played.send(()).unwrap();
                Ok(())
            },
            |_| {},
        ));
        a.tick().unwrap();
        assert!(received.try_recv().is_err());
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        a.tick().unwrap();
        a.tick().unwrap();
        received.recv_timeout(Duration::from_secs(2)).unwrap();
        received.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(a.session.as_ref().unwrap().completion_notified);
        a.session = Some(session::load(&a.checkpoint).unwrap());
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        a.tick().unwrap();
        a.audio.take();
        assert!(received.try_recv().is_err());
        assert!(session::load(&a.checkpoint).unwrap().completion_notified);
    }
    #[test]
    fn retrying_failed_jobs_allows_a_new_completion_notification() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let mut s = planned(root.path());
        s.state = BatchState::Finished;
        s.completion_notified = true;
        s.jobs[0].state = JobState::Failed("fixture".into());
        a.session = Some(s);
        a.command(Command::RetryFailed).unwrap();
        assert!(!a.session.as_ref().unwrap().completion_notified);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);
    }
    #[test]
    fn commands_have_one_owner_and_pause_prevents_dispatch() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let s = planned(root.path());
        a.command(Command::Start(s.clone())).unwrap();
        assert!(a.command(Command::Start(s)).is_err());
        a.command(Command::Resume).unwrap();
        a.command(Command::Pause).unwrap();
        a.tick().unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);
        assert_eq!(a.session.as_ref().unwrap().jobs[0].state, JobState::Pending);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        // The fixture is not an image; the conversion fails and the batch finishes.
        assert!(matches!(
            &a.session.as_ref().unwrap().jobs[0].state,
            JobState::Failed(error) if error.starts_with("cannot identify image file")
        ));
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        a.command(Command::RetryFailed).unwrap();
        assert_eq!(a.session.as_ref().unwrap().jobs[0].state, JobState::Pending);
    }
    #[test]
    fn crash_between_publish_and_checkpoint_is_recoverable() {
        let root = tempfile::tempdir().unwrap();
        let mut s = planned(root.path());
        let job = &mut s.jobs[0];
        prepare_job(job).unwrap();
        fs::write(&job.staging, b"converted").unwrap();
        job.state = JobState::Running;
        let path = root.path().join("session.json");
        session::save(&s, &path).unwrap();
        publish_output(&s.jobs[0], &s.config.output).unwrap();
        let loaded = session::load(&path).unwrap();
        assert_eq!(loaded.jobs[0].state, JobState::Pending);
        assert!(prepare_job(&loaded.jobs[0]).unwrap());
        fs::remove_file(&loaded.jobs[0].output).unwrap();
        fs::write(&loaded.jobs[0].output, b"unrelated").unwrap();
        assert!(prepare_job(&loaded.jobs[0]).is_err());
    }
    #[test]
    fn changed_source_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let s = planned(root.path());
        fs::write(&s.jobs[0].input, b"modified source").unwrap();
        assert!(prepare_job(&s.jobs[0]).is_err());
    }
    #[test]
    fn paused_batch_keeps_converted_and_extracted_data_until_finalization() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let mut s = planned(root.path());
        workspace::create(&s).unwrap();
        let temp = workspace::root(&s.config.output, s.id, s.version);
        fs::write(
            temp.join("extracted/archive-source.png"),
            b"extracted fixture",
        )
        .unwrap();
        fs::write(&s.jobs[0].staging, b"converted fixture").unwrap();
        s.jobs[0].state = JobState::Staged;
        s.state = BatchState::Paused;
        let output = s.jobs[0].output.clone();
        a.session = Some(s);
        a.stop().unwrap();
        a.tick().unwrap();
        assert!(temp.join("extracted/archive-source.png").exists());
        assert!(!output.exists());
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.jobs[0].state, JobState::Staged);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finalizing);
        assert!(!output.exists());
        a.tick().unwrap();
        assert!(output.exists());
        a.tick().unwrap();
        assert!(!temp.exists());
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert!(a.session.as_ref().unwrap().jobs[0].input.exists());
    }
    #[test]
    fn conflicting_final_output_keeps_staged_file_and_can_be_retried() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let mut s = planned(root.path());
        workspace::create(&s).unwrap();
        fs::write(&s.jobs[0].staging, b"converted").unwrap();
        fs::write(&s.jobs[0].output, b"unrelated").unwrap();
        s.jobs[0].state = JobState::Staged;
        s.state = BatchState::Finalizing;
        a.session = Some(s);
        assert!(a.tick().is_err());
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.state, BatchState::Paused);
        assert_eq!(restored.jobs[0].state, JobState::Staged);
        assert_eq!(fs::read(&restored.jobs[0].staging).unwrap(), b"converted");
        assert_eq!(fs::read(&restored.jobs[0].output).unwrap(), b"unrelated");
        fs::remove_file(&restored.jobs[0].output).unwrap();
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        a.tick().unwrap();
        a.tick().unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(fs::read(&restored.jobs[0].output).unwrap(), b"converted");
    }
    #[test]
    fn finalization_does_not_recreate_a_deleted_output_without_consent() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let mut s = planned(root.path());
        workspace::create(&s).unwrap();
        fs::write(&s.jobs[0].staging, b"converted").unwrap();
        fs::remove_dir(&s.config.output).unwrap();
        s.state = BatchState::Finalizing;
        s.jobs[0].state = JobState::Staged;
        a.session = Some(s);
        assert!(a.tick().is_err());
        let s = a.session.as_ref().unwrap();
        assert_eq!(s.state, BatchState::Paused);
        assert!(!s.config.output.exists());
        assert!(s.jobs[0].staging.exists());
    }
    #[test]
    fn force_stop_reaps_then_removes_partial_and_persists_pending() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        let mut s = planned(root.path());
        prepare_job(&s.jobs[0]).unwrap();
        fs::write(&s.jobs[0].staging, b"partial").unwrap();
        s.state = BatchState::Running;
        s.jobs[0].state = JobState::Running;
        a.session = Some(s);
        a.active = vec![(0, Conversion::sleeping_fixture())];
        a.command(Command::StopAndRequeue).unwrap();
        assert!(a.active.is_empty());
        let s = session::load(&a.checkpoint).unwrap();
        assert_eq!(s.state, BatchState::Paused);
        assert_eq!(s.jobs[0].state, JobState::Pending);
        assert!(!s.jobs[0].staging.exists());
        assert!(s.jobs[0].input.exists());
    }
    fn record_path(root: &std::path::Path) -> PathBuf {
        root.join("pending-shutdown.json")
    }
    fn scheduled(events: &Receiver<Event>) -> Vec<(PendingShutdown, bool)> {
        events
            .try_iter()
            .filter_map(|e| match e {
                Event::ShutdownScheduled { pending, restored } => Some((pending, restored)),
                _ => None,
            })
            .collect()
    }
    /// Finish a staged batch with shutdown on; returns the actor and its event receiver.
    fn finished_with_shutdown(
        root: &std::path::Path,
        power: &FakePower,
    ) -> (Actor, Receiver<Event>) {
        let (mut a, events) = actor_with(root, power.clone());
        a.log = Some(Log::open(&root.join("logs")).unwrap());
        a.session = Some(staged(root, SHUTDOWN));
        a.command(Command::Resume).unwrap();
        run_until_settled(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        (a, events)
    }
    #[test]
    fn shutdown_is_scheduled_once_on_finish_and_not_after_restore() {
        let root = tempfile::tempdir().unwrap();
        let power = FakePower::default();
        let (mut a, events) = actor_with(root.path(), power.clone());
        a.session = Some(staged(root.path(), SHUTDOWN));
        a.tick().unwrap();
        assert!(power.calls().is_empty()); // Paused: nothing finishes.
        a.command(Command::Resume).unwrap();
        run_until_settled(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(power.calls(), ["schedule 120"]);
        let id = a.session.as_ref().unwrap().id;
        let expected = PendingShutdown::new(id, power.now(), 120);
        assert_eq!(scheduled(&events), [(expected, false)]);
        assert_eq!(
            power::load_pending(&record_path(root.path())).unwrap(),
            Some(expected)
        );
        run_until_settled(&mut a);
        // A restored finished checkpoint passes through finalization again, already claimed.
        a.session = Some(session::load(&a.checkpoint).unwrap());
        a.command(Command::Resume).unwrap();
        run_until_settled(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(power.calls(), ["schedule 120"]);
    }
    #[test]
    fn shutdown_is_never_scheduled_on_stop_error_close_or_when_disabled() {
        let root = tempfile::tempdir().unwrap();
        let power = FakePower::default();
        let (mut a, _events) = actor_with(root.path(), power.clone());
        let mut s = planned(root.path());
        s.config.shutdown = SHUTDOWN;
        prepare_job(&s.jobs[0]).unwrap();
        s.state = BatchState::Running;
        s.jobs[0].state = JobState::Running;
        a.session = Some(s);
        a.active = vec![(0, Conversion::sleeping_fixture())];
        a.command(Command::StopAndRequeue).unwrap();
        a.tick().unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);

        // An engine error during finalization pauses the batch instead of finishing it.
        let other = tempfile::tempdir().unwrap();
        let mut s = staged(other.path(), SHUTDOWN);
        fs::write(&s.jobs[0].output, b"unrelated").unwrap();
        s.state = BatchState::Finalizing;
        a.session = Some(s);
        assert!(a.tick().is_err());
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);

        assert!(a.command(Command::Shutdown).unwrap()); // Application close.
        assert!(power.calls().is_empty());
        assert!(!record_path(root.path()).exists());

        let disabled = tempfile::tempdir().unwrap();
        let (mut a, _events) = actor_with(disabled.path(), power.clone());
        let off = ShutdownSettings {
            enabled: false,
            ..SHUTDOWN
        };
        a.session = Some(staged(disabled.path(), off));
        a.command(Command::Resume).unwrap();
        run_until_settled(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert!(power.calls().is_empty());
    }
    #[test]
    fn gui_log_records_are_written_without_a_command_record() {
        let root = tempfile::tempdir().unwrap();
        let mut a = actor(root.path());
        a.log = Some(Log::open(&root.path().join("logs")).unwrap());
        a.command(Command::Log {
            level: "WARN",
            event: "fonts_loaded",
            data: json!({"skipped":[{"file":"msyh.ttc"}]}),
        })
        .unwrap();
        let logged = records(root.path(), "fonts_loaded");
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0]["level"], "WARN");
        assert_eq!(logged[0]["data"]["skipped"][0]["file"], "msyh.ttc");
        assert!(records(root.path(), "command_received").is_empty());
        assert!(a.session.is_none());
    }
    #[test]
    fn batch_with_failed_jobs_still_shuts_down_and_records_the_failures() {
        let root = tempfile::tempdir().unwrap();
        let power = FakePower::default();
        let (mut a, _events) = actor_with(root.path(), power.clone());
        a.log = Some(Log::open(&root.path().join("logs")).unwrap());
        let mut s = planned(root.path());
        s.config.shutdown = ShutdownSettings {
            enabled: true,
            delay_minutes: 1,
        };
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        run_until_settled(&mut a); // The fixture converter does not exist, so the job fails.
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 1));
        assert_eq!(power.calls(), ["schedule 60"]);
        let scheduled = records(root.path(), "shutdown_scheduled");
        assert_eq!(scheduled.len(), 1);
        assert_eq!(scheduled[0]["level"], "WARN");
        assert_eq!(scheduled[0]["data"]["failed"], 1);
        assert_eq!(scheduled[0]["data"]["seconds"], 60);
        // Retry failed starts a new completion cycle, which shuts down again.
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        run_until_settled(&mut a);
        assert_eq!(power.calls(), ["schedule 60", "schedule 60"]);
    }
    #[test]
    fn failed_schedule_is_reported_and_leaves_no_record() {
        let root = tempfile::tempdir().unwrap();
        let power = FakePower {
            fail_schedule: true,
            ..FakePower::default()
        };
        let (_a, events) = finished_with_shutdown(root.path(), &power);
        // The scheduling failure is reported; the finished batch itself is unaffected.
        assert!(events.try_iter().any(
            |e| matches!(&e, Event::Error(m) if m.contains("Shutdown could not be scheduled"))
        ));
        assert_eq!(records(root.path(), "shutdown_failed").len(), 1);
        assert!(records(root.path(), "shutdown_scheduled").is_empty());
        assert!(!record_path(root.path()).exists());
    }
    #[test]
    fn cancel_removes_the_record_but_a_failed_cancel_keeps_it() {
        let root = tempfile::tempdir().unwrap();
        let power = FakePower {
            abort: AbortFixture::Fails,
            ..FakePower::default()
        };
        let (mut a, events) = finished_with_shutdown(root.path(), &power);
        assert!(record_path(root.path()).exists());
        a.command(Command::CancelShutdown).unwrap();
        assert!(
            events
                .try_iter()
                .any(|e| matches!(e, Event::ShutdownCancelFailed(_)))
        );
        assert_eq!(records(root.path(), "shutdown_cancel_failed").len(), 1);
        assert!(record_path(root.path()).exists());
        assert!(a.shutdown.is_some());

        a.power = Box::new(FakePower::default());
        a.command(Command::CancelShutdown).unwrap();
        assert!(
            events
                .try_iter()
                .any(|e| matches!(e, Event::ShutdownCancelled))
        );
        assert_eq!(records(root.path(), "shutdown_cancelled").len(), 1);
        assert!(!record_path(root.path()).exists());
        assert!(a.shutdown.is_none());
    }
    #[test]
    fn exit_code_1116_on_cancel_means_nothing_was_pending() {
        let root = tempfile::tempdir().unwrap();
        let power = FakePower {
            abort: AbortFixture::NothingPending,
            ..FakePower::default()
        };
        let (mut a, events) = finished_with_shutdown(root.path(), &power);
        let _ = events.try_iter().count();
        a.command(Command::CancelShutdown).unwrap();
        let received: Vec<_> = events.try_iter().collect();
        assert!(
            received
                .iter()
                .any(|e| matches!(e, Event::ShutdownNotPending))
        );
        assert!(!received.iter().any(|e| matches!(e, Event::Error(_))));
        assert_eq!(records(root.path(), "shutdown_not_pending").len(), 1);
        assert!(!record_path(root.path()).exists());
    }
    #[test]
    fn restart_restores_a_future_shutdown_and_clears_stale_records() {
        let power = FakePower::default();
        let now = power.now();
        let pending = PendingShutdown {
            batch_id: uuid::Uuid::new_v4(),
            scheduled_at: now - Duration::from_secs(30),
            deadline: now + Duration::from_secs(270),
        };
        let root = tempfile::tempdir().unwrap();
        power::save_pending(&record_path(root.path()), &pending).unwrap();
        let (mut a, events) = actor_with(root.path(), power.clone());
        a.restore_shutdown().unwrap();
        assert_eq!(scheduled(&events), [(pending, true)]);
        assert_eq!(a.shutdown, Some(pending));
        assert!(record_path(root.path()).exists());
        a.tick().unwrap();
        assert!(record_path(root.path()).exists());
        // Still running past the deadline: the record goes, while the app keeps running.
        power.advance(270);
        a.tick().unwrap();
        assert!(a.shutdown.is_none());
        assert!(!record_path(root.path()).exists());

        let stale = |pending: &PendingShutdown, power: &FakePower, reason: &str| {
            let root = tempfile::tempdir().unwrap();
            power::save_pending(&record_path(root.path()), pending).unwrap();
            let (mut a, events) = actor_with(root.path(), power.clone());
            a.log = Some(Log::open(&root.path().join("logs")).unwrap());
            a.restore_shutdown().unwrap();
            assert!(scheduled(&events).is_empty(), "{reason}");
            assert!(a.shutdown.is_none());
            assert!(!record_path(root.path()).exists());
            let cleared = records(root.path(), "shutdown_record_cleared");
            assert_eq!(cleared[0]["data"]["reason"], reason);
        };
        let past = PendingShutdown {
            deadline: now - Duration::from_secs(1),
            ..pending
        };
        stale(&past, &FakePower::default(), "deadline_passed");
        let rebooted = FakePower {
            boot: now - Duration::from_secs(10),
            ..FakePower::default()
        };
        stale(&pending, &rebooted, "rebooted");

        let root = tempfile::tempdir().unwrap();
        fs::write(record_path(root.path()), b"{truncated").unwrap();
        let (mut a, events) = actor_with(root.path(), FakePower::default());
        a.restore_shutdown().unwrap();
        assert!(scheduled(&events).is_empty());
        assert!(!record_path(root.path()).exists());
    }
    #[test]
    fn shutdown_setting_changes_mid_batch_and_survives_restore() {
        let off = ShutdownSettings {
            enabled: false,
            ..SHUTDOWN
        };
        // Enabled while running, then the app restarts before the batch finishes.
        let root = tempfile::tempdir().unwrap();
        let power = FakePower::default();
        let (mut a, _events) = actor_with(root.path(), power.clone());
        a.log = Some(Log::open(&root.path().join("logs")).unwrap());
        a.session = Some(staged(root.path(), off));
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finalizing);
        a.command(Command::SetShutdown(SHUTDOWN)).unwrap();
        assert_eq!(records(root.path(), "shutdown_setting_changed").len(), 1);
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.config.shutdown, SHUTDOWN);
        a.session = Some(restored);
        a.command(Command::Resume).unwrap();
        run_until_settled(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(power.calls(), ["schedule 120"]);
        // After the finish, a change is stored but never reschedules.
        a.command(Command::SetShutdown(ShutdownSettings {
            delay_minutes: 5,
            ..SHUTDOWN
        }))
        .unwrap();
        run_until_settled(&mut a);
        assert_eq!(power.calls(), ["schedule 120"]);
        let changed = records(root.path(), "shutdown_setting_changed");
        assert_eq!(changed[1]["data"]["already_finished"], true);

        // Disabled while running.
        let root = tempfile::tempdir().unwrap();
        let power = FakePower::default();
        let (mut a, events) = actor_with(root.path(), power.clone());
        a.session = Some(staged(root.path(), SHUTDOWN));
        a.command(Command::Resume).unwrap();
        a.command(Command::SetShutdown(off)).unwrap();
        // An invalid delay is reported without pausing the running batch.
        let invalid = ShutdownSettings {
            delay_minutes: 0,
            ..SHUTDOWN
        };
        a.command(Command::SetShutdown(invalid)).unwrap();
        assert!(events.try_iter().any(|e| matches!(e, Event::Error(_))));
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.config.shutdown), (BatchState::Running, off));
        run_until_settled(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert!(power.calls().is_empty());
    }
    #[test]
    fn out_of_range_delay_in_a_restored_session_is_clamped_with_a_warning() {
        for (stored, expected) in [(0, 1), (5_000, 1_440)] {
            let root = tempfile::tempdir().unwrap();
            let s = staged(
                root.path(),
                ShutdownSettings {
                    enabled: true,
                    delay_minutes: stored,
                },
            );
            let path = root.path().join("older.json");
            session::save(&s, &path).unwrap();
            let loaded = session::load(&path).unwrap(); // Loads instead of refusing.
            let (mut a, events) = actor_with(root.path(), FakePower::default());
            a.log = Some(Log::open(&root.path().join("logs")).unwrap());
            a.command(Command::Start(loaded)).unwrap();
            assert_eq!(
                a.session.as_ref().unwrap().config.shutdown.delay_minutes,
                expected
            );
            assert_eq!(
                session::load(&a.checkpoint)
                    .unwrap()
                    .config
                    .shutdown
                    .delay_minutes,
                expected
            );
            let clamped = records(root.path(), "shutdown_setting_clamped");
            assert_eq!(clamped[0]["level"], "WARN");
            assert!(events.try_iter().any(|e| matches!(e, Event::Notice(_))));
        }
    }
    /// Stands in for the date reader and the in-place patch. A read answers from `readings`
    /// by path, else as an MP4 without a date; a restore makes the next read of that path
    /// carry the value, or fails with the problem set in `fail_restore`.
    #[derive(Clone, Default)]
    struct FakeMedia {
        calls: Arc<Mutex<Vec<String>>>,
        readings: Arc<Mutex<HashMap<PathBuf, metadata::Reading>>>,
        fail_read: Arc<Mutex<Option<Problem>>>,
        fail_restore: Arc<Mutex<Option<Problem>>>,
        /// The restore "succeeds" but the file reads back with another date.
        wrong_value: Arc<Mutex<bool>>,
        /// The checkpoint to look at when a restore starts, and the job state and step it
        /// held at that moment.
        checkpoint: Option<PathBuf>,
        checkpointed: Arc<Mutex<Vec<(JobState, Step)>>>,
    }
    impl FakeMedia {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn tag(&self, path: &std::path::Path, reading: metadata::Reading) {
            self.readings.lock().unwrap().insert(path.into(), reading);
        }
    }
    fn failure(problem: Problem) -> metadata::Error {
        match problem {
            Problem::Io => metadata::Error::io(std::io::Error::other("fixture: file in use")),
            Problem::Damaged => metadata::Error::damaged("fixture: no moov box"),
            Problem::Unwritable => metadata::Error::unwritable("fixture: after 2040"),
        }
    }
    fn mp4(format: Option<&str>, stream: Option<&str>) -> metadata::Reading {
        let found = |value: Option<&str>, source: &str| {
            value.map(|value| metadata::Found {
                value: value.into(),
                source: source.into(),
            })
        };
        metadata::Reading {
            container: metadata::Container::Mp4,
            format: found(format, "mvhd v0"),
            stream: found(stream, "trak[0]/mdhd v0"),
            warning: None,
        }
    }
    impl Media for FakeMedia {
        fn read(&mut self, path: &std::path::Path) -> Result<metadata::Reading, metadata::Error> {
            let name = path.file_name().unwrap().to_string_lossy();
            self.calls.lock().unwrap().push(format!("read {name}"));
            if let Some(problem) = *self.fail_read.lock().unwrap() {
                return Err(failure(problem));
            }
            let readings = self.readings.lock().unwrap();
            Ok(readings.get(path).cloned().unwrap_or(mp4(None, None)))
        }
        fn restore(
            &mut self,
            path: &std::path::Path,
            value: &str,
        ) -> Result<metadata::Restored, metadata::Error> {
            let name = path.file_name().unwrap().to_string_lossy();
            self.calls
                .lock()
                .unwrap()
                .push(format!("restore {name} {value}"));
            if let Some(checkpoint) = &self.checkpoint {
                let job = session::load(checkpoint).unwrap().jobs.remove(0);
                self.checkpointed
                    .lock()
                    .unwrap()
                    .push((job.state, job.step));
            }
            if let Some(problem) = *self.fail_restore.lock().unwrap() {
                return Err(failure(problem));
            }
            fs::metadata(path).map_err(metadata::Error::io)?;
            let written = if *self.wrong_value.lock().unwrap() {
                "2001-01-01T00:00:00.000000Z"
            } else {
                value
            };
            self.tag(path, mp4(Some(written), Some(written)));
            Ok(metadata::Restored {
                raw: 0,
                boxes: 5,
                changed: 5,
                moov_offset: 32,
            })
        }
    }
    const TAKEN: &str = "2021-06-15T08:30:00.000000Z";
    /// An actor with a log and the given fake reader and patch.
    fn media_actor(root: &std::path::Path, media: &FakeMedia) -> (Actor, Receiver<Event>) {
        let (mut a, events) = actor_with(root, FakePower::default());
        a.log = Some(Log::open(&root.join("logs")).unwrap());
        a.media = Box::new(media.clone());
        (a, events)
    }
    fn planned_video(root: &std::path::Path) -> Session {
        let input = root.join("in");
        fs::create_dir(&input).unwrap();
        fs::write(input.join("clip.mp4"), b"source video").unwrap();
        fs::create_dir_all(root.join("out")).unwrap();
        let preset = root.join("preset.json");
        fs::write(&preset, br#"{"PresetList":[{"PresetName":"Fixture"}]}"#).unwrap();
        planner::plan(Config {
            preset,
            ..config(root)
        })
        .unwrap()
    }
    /// A running batch whose only video just finished encoding, as if HandBrake had exited.
    fn encoded(a: &mut Actor, root: &std::path::Path, creation_time: Option<&str>) {
        let mut s = planned_video(root);
        workspace::create(&s).unwrap();
        fs::write(&s.jobs[0].staging, b"encoded").unwrap();
        s.jobs[0].state = JobState::Running;
        s.jobs[0].creation_time = creation_time.map(Into::into);
        s.jobs[0].creation_tag = creation_time.map(|_| metadata::Tag::Format);
        s.state = BatchState::Running;
        a.session = Some(s);
        a.active = vec![(0, Conversion::exit_fixture(0, ""))];
    }
    /// Tick like the engine loop until no step runs and the batch rests.
    fn settle(a: &mut Actor) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            a.tick().unwrap();
            let busy = !a.active.is_empty()
                || a.moving.is_some()
                || a.listing.busy()
                || a.session.as_ref().is_some_and(|s| {
                    matches!(
                        s.state,
                        BatchState::Running | BatchState::Finalizing | BatchState::Pausing
                    )
                });
            if !busy {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "engine did not settle"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    fn job(a: &Actor) -> &Job {
        &a.session.as_ref().unwrap().jobs[0]
    }
    fn filename(path: &std::path::Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
    }
    #[test]
    fn source_creation_time_is_read_before_the_encoder_starts() {
        for (reading, tag) in [
            (
                mp4(Some(TAKEN), Some("2020-01-01T00:00:00.000000Z")),
                "format",
            ),
            (mp4(None, Some(TAKEN)), "video_stream"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let media = FakeMedia::default();
            let (mut a, _events) = media_actor(root.path(), &media);
            let s = planned_video(root.path());
            media.tag(&s.jobs[0].input, reading);
            a.session = Some(s);
            a.command(Command::Resume).unwrap();
            a.tick().unwrap();
            assert_eq!(media.calls(), ["read clip.mp4"]);
            assert_eq!(job(&a).creation_time.as_deref(), Some(TAKEN));
            let read = records(root.path(), "metadata_read");
            assert_eq!(read[0]["level"], "INFO");
            assert_eq!(read[0]["data"]["tag"], tag);
            assert_eq!(read[0]["data"]["creation_time"], TAKEN);
            assert_eq!(read[0]["data"]["container"], "mp4");
            // The fixture HandBrake does not exist, so the encode was attempted after the read.
            assert_eq!(records(root.path(), "job_start_failed").len(), 1);
            let restored = session::load(&a.checkpoint).unwrap();
            assert_eq!(restored.jobs[0].creation_time.as_deref(), Some(TAKEN));
            assert_eq!(restored.jobs[0].creation_tag.map(|t| t.name()), Some(tag));
        }
    }
    #[test]
    fn untagged_and_unknown_sources_are_encoded_and_published_without_a_restore() {
        let unknown = metadata::Reading {
            container: metadata::Container::Unknown,
            format: None,
            stream: None,
            warning: Some("fixture: not a container".into()),
        };
        for (reading, level) in [(mp4(None, None), "INFO"), (unknown, "WARN")] {
            let root = tempfile::tempdir().unwrap();
            let media = FakeMedia::default();
            let (mut a, _events) = media_actor(root.path(), &media);
            let s = planned_video(root.path());
            media.tag(&s.jobs[0].input, reading);
            a.session = Some(s);
            a.command(Command::Resume).unwrap();
            a.tick().unwrap();
            let read = records(root.path(), "metadata_read");
            assert_eq!(read[0]["level"], level);
            assert!(read[0]["data"]["creation_time"].is_null());
            assert_eq!(job(&a).creation_time, None);
            // Not a failure: the encode was attempted (the fixture HandBrake is missing).
            assert!(records(root.path(), "metadata_read_failed").is_empty());
            assert_eq!(records(root.path(), "job_start_failed").len(), 1);
        }

        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        let (mut a, _events) = media_actor(root.path(), &media);
        encoded(&mut a, root.path(), None);
        let output = job(&a).output.clone();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(job(&a).state, JobState::Completed);
        assert_eq!(fs::read(output).unwrap(), b"encoded");
        assert!(media.calls().is_empty());
    }
    #[test]
    fn unreadable_source_fails_the_job_before_encoding() {
        for problem in [Problem::Io, Problem::Damaged] {
            let root = tempfile::tempdir().unwrap();
            let media = FakeMedia::default();
            *media.fail_read.lock().unwrap() = Some(problem);
            let (mut a, _events) = media_actor(root.path(), &media);
            a.session = Some(planned_video(root.path()));
            a.command(Command::Resume).unwrap();
            a.tick().unwrap();
            let JobState::Failed(error) = &job(&a).state else {
                panic!("expected a failed job");
            };
            assert!(error.contains("was not encoded"), "{error}");
            let failed = records(root.path(), "metadata_read_failed");
            assert_eq!(failed[0]["data"]["problem"], json!(problem));
            assert!(records(root.path(), "job_started").is_empty());
        }
    }
    #[test]
    fn tagged_encode_gets_its_date_in_staging_before_publish_and_pause_does_not_wait() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let media = FakeMedia {
            checkpoint: Some(a.checkpoint.clone()),
            ..FakeMedia::default()
        };
        a.media = Box::new(media.clone());
        encoded(&mut a, root.path(), Some(TAKEN));
        let (staging, output) = (job(&a).staging.clone(), job(&a).output.clone());
        let source = fs::read(&job(&a).input).unwrap();
        a.command(Command::Pause).unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Pausing);
        // The tick that collects the encode restores its date and settles the pause: there
        // is no process to wait for, so the restore step is never seen in progress.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while a.session.as_ref().unwrap().state == BatchState::Pausing {
            assert_eq!(job(&a).step, Step::Convert);
            assert!(
                std::time::Instant::now() < deadline,
                "the pause did not settle"
            );
            thread::sleep(Duration::from_millis(5));
            a.tick().unwrap();
        }
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);
        assert_eq!(
            (job(&a).state.clone(), job(&a).step),
            (JobState::Staged, Step::Convert)
        );
        // The checkpoint said Metadata before the encode was touched; a restart at that
        // moment loads it as pending with only the restore left.
        assert_eq!(
            *media.checkpointed.lock().unwrap(),
            [(JobState::Pending, Step::Metadata)]
        );
        assert_eq!(
            media.calls(),
            [
                format!("restore {} {TAKEN}", filename(&staging)),
                format!("read {}", filename(&staging))
            ]
        );
        assert!(!output.exists()); // Publication still waits for Finalizing.
        let restored = records(root.path(), "metadata_restored");
        assert_eq!(restored[0]["data"]["creation_time"], TAKEN);
        assert_eq!(restored[0]["data"]["tag"], "format");
        assert_eq!(restored[0]["data"]["boxes"], 5);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(fs::read(&output).unwrap(), b"encoded");
        assert_eq!(fs::read(&job(&a).input).unwrap(), source); // Source untouched.
        for event in [
            "conversion_encoded",
            "metadata_restored",
            "conversion_staged",
            "output_published",
        ] {
            assert_eq!(records(root.path(), event).len(), 1, "{event}");
        }
        assert!(records(root.path(), "metadata_restore_failed").is_empty());
    }
    /// A batch whose only video failed in the date restore, settled.
    fn failed_restore(
        root: &std::path::Path,
        media: &FakeMedia,
        problem: Option<Problem>,
    ) -> (Actor, PathBuf, PathBuf) {
        *media.fail_restore.lock().unwrap() = problem;
        let (mut a, _events) = media_actor(root, media);
        encoded(&mut a, root, Some(TAKEN));
        let (staging, output) = (job(&a).staging.clone(), job(&a).output.clone());
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 1));
        assert!(!output.exists()); // Never published without its date.
        (a, staging, output)
    }
    #[test]
    fn restore_failures_keep_the_encode_and_retry_runs_only_the_restore() {
        for (problem, wrong_value, expected) in [
            (Some(Problem::Unwritable), false, "unwritable"),
            (Some(Problem::Io), false, "io"),
            // The patch reported success, but the file reads back with another date.
            (None, true, "unwritable"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let media = FakeMedia::default();
            *media.wrong_value.lock().unwrap() = wrong_value;
            let (mut a, staging, output) = failed_restore(root.path(), &media, problem);
            let JobState::Failed(error) = &job(&a).state else {
                panic!("expected a failed job");
            };
            assert!(error.contains("converted video is kept"), "{error}");
            assert_eq!(job(&a).step, Step::Metadata);
            assert_eq!(fs::read(&staging).unwrap(), b"encoded");
            let failed = records(root.path(), "metadata_restore_failed");
            assert_eq!(failed[0]["data"]["problem"], expected);
            assert_eq!(failed[0]["data"]["encode_kept"], true);
            assert_eq!(failed[0]["data"]["creation_time"], TAKEN);
            // The step and the date survive a restart.
            let restored = session::load(&a.checkpoint).unwrap();
            assert_eq!(restored.jobs[0].step, Step::Metadata);
            assert_eq!(restored.jobs[0].creation_time.as_deref(), Some(TAKEN));
            a.session = Some(restored);
            *media.fail_restore.lock().unwrap() = None;
            *media.wrong_value.lock().unwrap() = false;
            media.calls.lock().unwrap().clear();
            a.command(Command::RetryFailed).unwrap();
            a.command(Command::Resume).unwrap();
            settle(&mut a);
            assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
            assert_eq!(job(&a).state, JobState::Completed);
            assert_eq!(fs::read(&output).unwrap(), b"encoded");
            // Only the kept encode was checked and restored; HandBrake never ran again (its
            // fixture path does not exist, so an encode attempt would have failed the job).
            let name = filename(&staging);
            assert_eq!(
                media.calls(),
                [
                    format!("read {name}"),
                    format!("restore {name} {TAKEN}"),
                    format!("read {name}")
                ]
            );
            assert!(records(root.path(), "job_started").is_empty());
            assert!(records(root.path(), "job_start_failed").is_empty());
            assert_eq!(records(root.path(), "metadata_retry_restore_only").len(), 1);
        }
    }
    #[test]
    fn a_damaged_encode_is_discarded_and_retry_encodes_again() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        let (mut a, staging, _) = failed_restore(root.path(), &media, Some(Problem::Damaged));
        let JobState::Failed(error) = &job(&a).state else {
            panic!("expected a failed job");
        };
        assert!(error.contains("converts it again"), "{error}");
        assert_eq!(job(&a).step, Step::Convert);
        assert!(!staging.exists());
        let failed = records(root.path(), "metadata_restore_failed");
        assert_eq!(failed[0]["data"]["problem"], "damaged");
        assert_eq!(failed[0]["data"]["encode_kept"], false);
        media.calls.lock().unwrap().clear();
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        // The source is read again, then the encoder is launched (and fails in this fixture).
        assert_eq!(media.calls(), ["read clip.mp4"]);
        assert_eq!(records(root.path(), "job_start_failed").len(), 1);
    }
    #[test]
    fn missing_or_damaged_kept_encode_falls_back_to_a_full_encode() {
        for damaged in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let media = FakeMedia::default();
            let (mut a, staging, _) =
                failed_restore(root.path(), &media, Some(Problem::Unwritable));
            if damaged {
                // The kept encode reads as damaged at retry, the source still reads.
                let input = job(&a).input.clone();
                media.tag(&input, mp4(Some(TAKEN), None));
                media.tag(
                    &staging,
                    metadata::Reading {
                        container: metadata::Container::Unknown,
                        ..mp4(None, None)
                    },
                );
            } else {
                fs::remove_file(&staging).unwrap();
            }
            media.calls.lock().unwrap().clear();
            a.command(Command::RetryFailed).unwrap();
            a.command(Command::Resume).unwrap();
            a.tick().unwrap();
            let missing = records(root.path(), "metadata_encode_missing");
            assert_eq!(missing[0]["level"], "WARN");
            let reason = missing[0]["data"]["reason"].as_str().unwrap();
            assert!(
                reason.contains(if damaged { "not an MP4" } else { "missing" }),
                "{reason}"
            );
            assert_eq!(job(&a).step, Step::Convert);
            assert!(!staging.exists());
            // The source is read again, then the encoder is launched (and fails here).
            let mut expected = vec![];
            if damaged {
                expected.push(format!("read {}", filename(&staging)));
            }
            expected.push("read clip.mp4".to_owned());
            assert_eq!(media.calls(), expected);
            assert_eq!(records(root.path(), "job_start_failed").len(), 1);
        }
    }
    #[test]
    fn an_unreadable_kept_encode_at_retry_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        let (mut a, staging, _) = failed_restore(root.path(), &media, Some(Problem::Io));
        *media.fail_read.lock().unwrap() = Some(Problem::Io);
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let JobState::Failed(error) = &job(&a).state else {
            panic!("expected a failed job");
        };
        assert!(error.contains("could not be read"), "{error}");
        assert_eq!(job(&a).step, Step::Metadata);
        assert_eq!(fs::read(&staging).unwrap(), b"encoded");
        assert!(records(root.path(), "metadata_encode_missing").is_empty());
        assert_eq!(records(root.path(), "metadata_restore_failed").len(), 2);
    }
    #[test]
    fn a_checkpoint_of_the_ffmpeg_remux_build_resumes_with_only_the_restore() {
        // Written while the former ffmpeg remux ran (Running) or after it was stopped
        // (Pending): no `creation_tag`, and possibly a partial `.remux.mp4` beside the encode.
        for state in ["Running", "Pending"] {
            let root = tempfile::tempdir().unwrap();
            let media = FakeMedia::default();
            let (mut a, _events) = media_actor(root.path(), &media);
            let mut s = planned_video(root.path());
            workspace::create(&s).unwrap();
            fs::write(&s.jobs[0].staging, b"encoded").unwrap();
            fs::write(s.jobs[0].staging.with_extension("remux.mp4"), b"partial").unwrap();
            s.state = BatchState::Paused;
            let mut value = serde_json::to_value(&s).unwrap();
            let job_value = &mut value["jobs"][0];
            job_value["state"] = json!(state);
            job_value["step"] = json!("Metadata");
            job_value["creation_time"] = json!(TAKEN);
            value["config"]["ffprobe"] = json!("C:/ffmpeg/bin/ffprobe.exe");
            value["config"]["ffmpeg"] = json!("C:/ffmpeg/bin/ffmpeg.exe");
            fs::write(&a.checkpoint, serde_json::to_vec(&value).unwrap()).unwrap();
            let loaded = session::load(&a.checkpoint).unwrap();
            assert_eq!(
                (loaded.jobs[0].state.clone(), loaded.jobs[0].step),
                (JobState::Pending, Step::Metadata)
            );
            let staging = loaded.jobs[0].staging.clone();
            a.session = Some(loaded);
            a.command(Command::Resume).unwrap();
            settle(&mut a);
            assert_eq!(job(&a).state, JobState::Completed, "{state}");
            assert_eq!(fs::read(&job(&a).output).unwrap(), b"encoded");
            assert!(records(root.path(), "job_started").is_empty());
            assert_eq!(records(root.path(), "metadata_retry_restore_only").len(), 1);
            let restored = records(root.path(), "metadata_restored");
            assert!(restored[0]["data"]["tag"].is_null());
            assert_eq!(
                media.calls(),
                [
                    format!("read {}", filename(&staging)),
                    format!("restore {} {TAKEN}", filename(&staging)),
                    format!("read {}", filename(&staging))
                ]
            );
        }
    }
    #[test]
    fn a_scan_with_videos_needs_no_metadata_tool() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        let (mut a, _events) = media_actor(root.path(), &media);
        let config = planned_video(root.path()).config;
        a.command(Command::Plan(config)).unwrap();
        assert!(a.session.is_some());
        assert!(media.calls().is_empty()); // The source is read when its encode starts.
    }
    /// A paused image batch, staged, whose source was last modified in 2001.
    fn staged_old_source(root: &std::path::Path, keep: bool) -> Session {
        let mut s = staged(root, ShutdownSettings::default());
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(&s.jobs[0].input)
            .unwrap()
            .set_modified(old)
            .unwrap();
        s.jobs[0].source_modified = planner::fingerprint(&s.jobs[0].input).unwrap().1;
        s.config.keep_modified_time = keep;
        s
    }
    #[test]
    fn keep_modified_time_gives_the_published_output_the_source_time() {
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        for keep in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
            a.session = Some(staged_old_source(root.path(), keep));
            let output = job(&a).output.clone();
            a.command(Command::Resume).unwrap();
            settle(&mut a);
            assert_eq!(job(&a).state, JobState::Completed);
            assert!(!job(&a).staging.exists());
            // Both the file itself and its directory entry, which Explorer lists.
            let listed = fs::read_dir(output.parent().unwrap())
                .unwrap()
                .map(Result::unwrap)
                .find(|e| e.path().file_name() == output.file_name())
                .unwrap()
                .metadata()
                .unwrap()
                .modified()
                .unwrap();
            let modified = fs::metadata(&output).unwrap().modified().unwrap();
            assert_eq!(modified == old, keep);
            assert_eq!(listed == old, keep);
            assert_eq!(job(&a).input.metadata().unwrap().modified().unwrap(), old);
            assert!(records(root.path(), "modified_time_failed").is_empty());
        }
    }
    #[test]
    fn modified_time_failure_is_only_a_warning() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = staged_old_source(root.path(), true);
        s.jobs[0].source_modified = u128::MAX;
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 1));
        assert!(job(&a).output.is_file());
        let failed = records(root.path(), "modified_time_failed");
        assert_eq!(failed[0]["level"], "WARN");
        assert!(events.try_iter().any(
            |e| matches!(&e, Event::Notice(m) if m.contains("without its original modified time"))
        ));
    }
    const OLD: Duration = Duration::from_secs(1_000_000_000);
    /// A copy-only batch with tools that cannot run: files modified in 2001, one of them
    /// not media and one empty, plus an empty folder.
    /// A batch of two real PNG images (`a.png` 300×200, `b.png` 40×20) converting to 100 px.
    fn planned_images(root: &std::path::Path) -> Session {
        let input = root.join("in");
        fs::create_dir_all(&input).unwrap();
        for (name, width, height) in [("a.png", 300, 200), ("b.png", 40, 20)] {
            image::RgbImage::from_fn(width, height, |x, y| image::Rgb([x as u8, y as u8, 80]))
                .save(input.join(name))
                .unwrap();
        }
        fs::create_dir_all(root.join("out")).unwrap();
        planner::plan(Config {
            resolution: [100, 100],
            ..config(root)
        })
        .unwrap()
    }
    #[test]
    fn images_convert_in_the_app_and_log_their_steps() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let config = planned_images(root.path()).config;
        a.command(Command::Plan(config)).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!(
            (s.state, s.completed(), s.failed()),
            (BatchState::Finished, 2, 0)
        );
        let sizes: Vec<_> = s
            .jobs
            .iter()
            .map(|j| image::image_dimensions(&j.output).unwrap())
            .collect();
        assert_eq!(sizes, [(100, 67), (40, 20)]);
        let started = records(root.path(), "job_started");
        assert!(started.iter().all(|r| r["data"]["converter_pid"].is_null()
            && r["data"]["executable"].is_null()
            && r["data"]["kind"] == "Image"));
        let staged = records(root.path(), "conversion_staged");
        let image = &staged[0]["data"]["image"];
        assert_eq!(
            (image["width"].as_u64(), image["height"].as_u64()),
            (Some(100), Some(67))
        );
        assert_eq!(image["source_width"], 300);
        assert_eq!(image["format"], "Png/Rgb8");
        assert_eq!(image["decoder"], "image");
        assert_eq!(image["extension"], "jpg");
        assert_eq!(
            (&staged[0]["data"]["format"], &staged[0]["data"]["alpha"]),
            (&json!("jpeg"), &json!(false))
        );
        for step in ["read_ms", "decode_ms", "resize_ms", "encode_ms", "write_ms"] {
            assert!(image[step].as_f64().is_some(), "{step}");
        }
    }
    /// `Album/a.png` (300×200, transparent on its right half) and `Album/b.png` (opaque),
    /// planned with Rename at 100 px, so both are resized and `a` is always a WebP encode.
    fn transparent_album(root: &std::path::Path) -> Config {
        let album = root.join("in").join("Album");
        fs::create_dir_all(&album).unwrap();
        fs::create_dir_all(root.join("out")).unwrap();
        image::RgbaImage::from_fn(300, 200, |x, _| {
            image::Rgba(if x < 150 {
                [200, 40, 40, 255]
            } else {
                [0, 0, 0, 0]
            })
        })
        .save(album.join("a.png"))
        .unwrap();
        image::RgbImage::from_fn(300, 200, |x, y| image::Rgb([x as u8, y as u8, 80]))
            .save(album.join("b.png"))
            .unwrap();
        Config {
            resolution: [100, 100],
            rename: true,
            ..config(root)
        }
    }
    #[test]
    fn a_planned_jpg_with_transparency_is_published_as_webp() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        a.command(Command::Plan(transparent_album(root.path())))
            .unwrap();
        let out = session(&a).config.output.join("Album");
        let planned: Vec<_> = session(&a).jobs.iter().map(|j| j.output.clone()).collect();
        assert_eq!(planned, [out.join("Album 1.jpg"), out.join("Album 2.jpg")]);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!(
            (s.state, s.completed(), s.failed()),
            (BatchState::Finished, 2, 0)
        );
        // The transparent image keeps its number and changes only its extension.
        let outputs: Vec<_> = s.jobs.iter().map(|j| j.output.clone()).collect();
        assert_eq!(outputs, [out.join("Album 1.webp"), out.join("Album 2.jpg")]);
        assert!(!out.join("Album 1.jpg").exists());
        let webp = fs::read(out.join("Album 1.webp")).unwrap();
        assert_eq!(
            image::guess_format(&webp).unwrap(),
            image::ImageFormat::WebP
        );
        let decoded = image::load_from_memory(&webp).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (100, 67));
        assert_eq!(decoded.get_pixel(5, 30), &image::Rgba([200, 40, 40, 255]));
        assert_eq!(decoded.get_pixel(95, 30)[3], 0);
        // Sizes come from the published files.
        let published: Vec<u64> = s
            .jobs
            .iter()
            .map(|j| fs::metadata(&j.output).unwrap().len())
            .collect();
        let sizes: Vec<u64> = s.jobs.iter().map(|j| j.output_size.unwrap()).collect();
        assert_eq!(sizes, published);
        assert_eq!(s.sizes().unwrap().output, published.iter().sum::<u64>());
        let staged = records(root.path(), "conversion_staged");
        let logged: Vec<_> = staged
            .iter()
            .map(|r| {
                let data = &r["data"];
                (
                    data["format"].clone(),
                    data["alpha"].clone(),
                    data["image"]["extension"].clone(),
                    data["output"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            logged,
            [
                (
                    json!("webp"),
                    json!(true),
                    json!("webp"),
                    out.join("Album 1.webp").to_string_lossy().into_owned()
                ),
                (
                    json!("jpeg"),
                    json!(false),
                    json!("jpg"),
                    out.join("Album 2.jpg").to_string_lossy().into_owned()
                ),
            ]
        );
        // The group preview lists both extensions.
        let overview = crate::groups::Overview::new(s);
        assert_eq!(overview.groups[0].preview, "→ Album 1..2 (.webp, .jpg)");
    }
    #[test]
    fn a_taken_webp_name_fails_only_the_transparent_image() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        a.command(Command::Plan(transparent_album(root.path())))
            .unwrap();
        // Arrives after the scan; the plan checked only the `.jpg` names anyway.
        let taken = session(&a).config.output.join("Album").join("Album 1.webp");
        fs::create_dir_all(taken.parent().unwrap()).unwrap();
        fs::write(&taken, b"existing").unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!(
            (s.state, s.completed(), s.failed()),
            (BatchState::Finished, 1, 1)
        );
        let message = failure_message(&s.jobs[0]);
        assert!(message.contains("already exists"), "{message}");
        assert!(s.jobs[0].output.ends_with("Album 1.jpg"));
        assert!(!s.jobs[0].staging.exists());
        assert_eq!(fs::read(&taken).unwrap(), b"existing");
        assert!(!taken.with_extension("jpg").exists());
        assert!(s.jobs[1].output.is_file());
        assert_eq!(records(root.path(), "conversion_failed").len(), 1);

        // Without Rename, an animated WebP copy can hold the name the image would take.
        let other = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(other.path(), &FakeMedia::default());
        let config = transparent_album(other.path());
        let album = config.input.join("Album");
        fs::remove_file(album.join("b.png")).unwrap();
        let mut animated = b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0".to_vec();
        animated.extend_from_slice(&[0x12, 0, 0, 0, 23, 0, 0, 15, 0, 0]);
        fs::write(album.join("a.webp"), &animated).unwrap();
        a.command(Command::Plan(Config {
            rename: false,
            ..config
        }))
        .unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!((s.completed(), s.failed()), (1, 1));
        let image = s.jobs.iter().find(|j| j.kind == Kind::Image).unwrap();
        let message = failure_message(image);
        assert!(message.contains("Output name collision"), "{message}");
        let out = s.config.output.join("Album");
        assert_eq!(fs::read(out.join("a.webp")).unwrap(), animated);
        assert!(!out.join("a.jpg").exists());
    }
    #[test]
    fn pause_waits_for_an_image_and_force_stop_requeues_it() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let config = planned_images(root.path()).config;
        a.command(Command::Plan(config)).unwrap();
        a.command(Command::Resume).unwrap();
        a.tick().unwrap(); // The first image starts.
        assert!(!a.active.is_empty());
        a.command(Command::Pause).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!(s.state, BatchState::Paused);
        assert_eq!(
            s.jobs.iter().map(|j| j.state.clone()).collect::<Vec<_>>(),
            [JobState::Staged, JobState::Pending]
        );
        assert!(!s.jobs[0].output.exists()); // Published only when Finalizing.

        // Force stop while the second image is in the middle of a step.
        a.command(Command::Resume).unwrap();
        let s = a.session.as_mut().unwrap();
        s.jobs[1].state = JobState::Running;
        let staging = s.jobs[1].staging.clone();
        a.active = vec![(1, Conversion::unfinished_image_fixture(&staging))];
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !staging.exists() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        a.command(Command::StopAndRequeue).unwrap();
        assert!(a.active.is_empty());
        assert!(!staging.exists());
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.state, BatchState::Paused);
        assert_eq!(restored.jobs[1].state, JobState::Pending);
        let stopped = records(root.path(), "converter_stop_requested");
        assert!(stopped[0]["data"]["converter_pid"].is_null());
        assert_eq!(records(root.path(), "partial_removed_requeued").len(), 1);
        // Like after an app close: the restored queue converts the image from the start.
        a.session = Some(restored);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 2));
        assert_eq!(
            image::image_dimensions(&s.jobs[1].output).unwrap(),
            (40, 20)
        );
    }
    #[test]
    fn a_damaged_image_fails_with_its_reason_and_keeps_no_staging_file() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let mut config = planned_images(root.path()).config;
        let source = config.input.join("a.png");
        let bytes = fs::read(&source).unwrap();
        fs::write(&source, &bytes[..bytes.len() / 2]).unwrap();
        config.keep_modified_time = true;
        a.command(Command::Plan(config)).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.completed(), s.failed()), (1, 1));
        let JobState::Failed(error) = &s.jobs[0].state else {
            panic!("{:?}", s.jobs[0].state)
        };
        assert!(error.starts_with("image file is truncated"), "{error}");
        assert!(!s.jobs[0].staging.exists() && !s.jobs[0].output.exists());
        let failed = records(root.path(), "conversion_failed");
        assert_eq!(failed.len(), 1);
        assert!(failed[0]["data"]["image"].is_null());
        // The other image got its source's modified time.
        assert_eq!(modified(&s.jobs[1].output), modified(&s.jobs[1].input));
    }
    fn planned_copy(root: &std::path::Path) -> Session {
        let input = root.join("in");
        for (name, bytes) in [
            ("a.txt", &b"text"[..]),
            ("Album/photo.png", b"not really a png"),
            ("Album/empty.bin", b""),
        ] {
            let path = input.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + OLD)
                .unwrap();
        }
        fs::create_dir_all(input.join("Album/Empty")).unwrap();
        fs::create_dir_all(root.join("out")).unwrap();
        planner::plan(Config {
            convert: false,
            ..config(root)
        })
        .unwrap()
    }
    fn modified(path: &std::path::Path) -> SystemTime {
        fs::metadata(path).unwrap().modified().unwrap()
    }
    #[test]
    fn copy_only_batch_needs_no_tool_and_keeps_bytes_times_and_empty_folders() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        let (mut a, _events) = media_actor(root.path(), &media);
        let config = planned_copy(root.path()).config;
        assert!(!config.keep_modified_time);
        a.command(Command::Plan(config)).unwrap();
        assert!(media.calls().is_empty());
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!(
            (s.state, s.completed(), s.failed()),
            (BatchState::Finished, 3, 0)
        );
        for job in &s.jobs {
            assert_eq!(job.kind, Kind::Copy);
            assert_eq!(
                fs::read(&job.output).unwrap(),
                fs::read(&job.input).unwrap()
            );
            assert_eq!(modified(&job.output), SystemTime::UNIX_EPOCH + OLD);
        }
        assert!(s.config.output.join("Album/Empty").is_dir());
        assert!(s.folders.is_empty());
        assert!(!workspace::root(&s.config.output, s.id, s.version).exists());
        let started = records(root.path(), "job_started");
        assert_eq!(started.len(), 3);
        assert!(started.iter().all(|r| r["data"]["converter_pid"].is_null()
            && r["data"]["executable"].is_null()
            && r["data"]["kind"] == "Copy"));
        let published = records(root.path(), "output_published");
        assert!(
            published
                .iter()
                .all(|r| r["data"]["keep_modified_time"] == true)
        );
        let folders = records(root.path(), "folder_published");
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0]["data"]["existed"], false);
    }
    fn snapshots(events: &Receiver<Event>) -> Vec<Session> {
        events
            .try_iter()
            .filter_map(|e| match e {
                Event::Snapshot(s) => Some(*s),
                _ => None,
            })
            .collect()
    }
    #[test]
    fn a_finished_job_is_reported_with_the_next_one_already_running() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        a.command(Command::Plan(planned_copy(root.path()).config))
            .unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let seen = snapshots(&events);
        let running = |s: &Session| s.jobs.iter().position(|j| j.state == JobState::Running);
        let first = seen.iter().position(|s| running(s).is_some()).unwrap();
        // Once the first job ran, a running batch with pending files always has one running:
        // no snapshot falls between one job's end and the next one's start.
        for s in &seen[first..] {
            if s.state == BatchState::Running && s.jobs.iter().any(|j| j.state == JobState::Pending)
            {
                assert!(running(s).is_some(), "{:?}", s.jobs);
            }
        }
        // The previous job's result arrives with the next one running.
        let staged = seen
            .iter()
            .find(|s| s.jobs[0].state == JobState::Staged)
            .unwrap();
        assert_eq!(running(staged), Some(1));
        assert_eq!(seen.last().unwrap().state, BatchState::Finished);

        // A pause still reports the finished file at once: nothing is dispatched after it.
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        a.command(Command::Plan(planned_copy(root.path()).config))
            .unwrap();
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        a.command(Command::Pause).unwrap();
        settle(&mut a);
        let last = snapshots(&events).pop().unwrap();
        assert_eq!(last.state, BatchState::Paused);
        assert_eq!(
            last.jobs
                .iter()
                .map(|j| j.state.clone())
                .collect::<Vec<_>>(),
            [JobState::Staged, JobState::Pending, JobState::Pending]
        );
    }
    #[test]
    fn pause_waits_for_a_copy_and_force_stop_requeues_it() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = planned_copy(root.path());
        workspace::create(&s).unwrap();
        prepare_job(&s.jobs[0]).unwrap();
        s.state = BatchState::Running;
        s.jobs[0].state = JobState::Running;
        let (staging, size) = (s.jobs[0].staging.clone(), s.jobs[0].source_size);
        a.session = Some(s);
        a.active = vec![(0, Conversion::slow_copy_fixture(&staging, size))];
        a.command(Command::Pause).unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Pausing);
        settle(&mut a);
        // The copy finished as the current file; nothing is published before Finalizing.
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);
        assert_eq!(job(&a).state, JobState::Staged);
        assert_eq!(fs::metadata(&staging).unwrap().len(), size);
        assert!(!job(&a).output.exists());

        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = planned_copy(root.path());
        workspace::create(&s).unwrap();
        prepare_job(&s.jobs[0]).unwrap();
        s.state = BatchState::Running;
        s.jobs[0].state = JobState::Running;
        let (staging, id) = (s.jobs[0].staging.clone(), s.jobs[0].id);
        a.session = Some(s);
        a.active = vec![(0, Conversion::slow_copy_fixture(&staging, 1 << 30))];
        for _ in 0..30 {
            a.tick().unwrap();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            events
                .try_iter()
                .any(|e| matches!(e, Event::Progress { job, .. } if job == id))
        );
        assert!(staging.is_file());
        let started = std::time::Instant::now();
        a.command(Command::StopAndRequeue).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(a.active.is_empty());
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.state, BatchState::Paused);
        assert_eq!(restored.jobs[0].state, JobState::Pending);
        assert!(!staging.exists());
        let stopped = records(root.path(), "converter_stop_requested");
        assert!(stopped[0]["data"]["converter_pid"].is_null());
        assert_eq!(records(root.path(), "partial_removed_requeued").len(), 1);
        // Resume copies the file again from its beginning.
        a.session = Some(restored);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 3));
        assert_eq!(
            fs::read(&job(&a).output).unwrap(),
            fs::read(&job(&a).input).unwrap()
        );
    }
    #[test]
    fn failed_copy_is_retried_once_the_source_is_restored() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let s = planned_copy(root.path());
        let index = s
            .jobs
            .iter()
            .position(|j| j.input.ends_with("a.txt"))
            .unwrap();
        let (input, output) = (s.jobs[index].input.clone(), s.jobs[index].output.clone());
        fs::write(&input, b"changed since the scan").unwrap();
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!(
            (s.state, s.completed(), s.failed()),
            (BatchState::Finished, 2, 1)
        );
        let JobState::Failed(error) = &s.jobs[index].state else {
            panic!("expected a failed copy");
        };
        assert!(error.contains("Source changed"), "{error}");
        assert!(!output.exists());
        assert!(workspace::root(&s.config.output, s.id, s.version).exists());
        fs::write(&input, b"text").unwrap();
        fs::File::options()
            .write(true)
            .open(&input)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + OLD)
            .unwrap();
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 3));
        assert_eq!(fs::read(&output).unwrap(), b"text");
        assert_eq!(modified(&output), SystemTime::UNIX_EPOCH + OLD);
    }
    #[test]
    fn a_file_in_place_of_an_empty_folder_pauses_finalization() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let s = planned_copy(root.path());
        let folder = s.folders[0].clone();
        a.session = Some(s);
        fs::create_dir_all(folder.parent().unwrap()).unwrap();
        fs::write(&folder, b"appeared after the scan").unwrap();
        a.command(Command::Resume).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let error = loop {
            assert!(std::time::Instant::now() < deadline, "no error");
            match a.tick() {
                Err(error) => break error.to_string(),
                Ok(()) => thread::sleep(Duration::from_millis(10)),
            }
        };
        assert!(error.contains("blocked by an existing file"), "{error}");
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Paused, 3));
        assert_eq!(s.folders, std::slice::from_ref(&folder));
        assert_eq!(fs::read(&folder).unwrap(), b"appeared after the scan");
    }

    /// What the fake 7-Zip does when it extracts an archive.
    #[derive(Clone)]
    enum Unpack {
        /// Write these files into the target and exit with 0.
        Files(Vec<(&'static str, &'static [u8])>),
        /// Write a partial file, then exit with this code and stderr.
        Fail(i32, &'static str),
        /// Write a partial file and run until stopped, printing a progress line.
        Hang,
        /// Write a file into the target and one beside it, then exit with 0.
        Escape,
    }
    /// Stands in for 7-Zip. A listing answers from `listings` by archive file name, by
    /// default one plain 10-byte file. An extraction does what `unpack` says for the name,
    /// by default writing `photo.png`. An archive in `secrets` is encrypted like 7-Zip sees
    /// it: entries marked encrypted in the listing, or (headers) a listing that fails without
    /// its password, and "Wrong password" from an extraction with another password.
    #[derive(Clone, Default)]
    struct FakeArchiver {
        calls: Arc<Mutex<Vec<String>>>,
        fail_check: bool,
        missing_tool: bool,
        listings: Arc<Mutex<std::collections::HashMap<String, crate::worker::Captured>>>,
        unpack: Arc<Mutex<std::collections::HashMap<String, Unpack>>>,
        args: Arc<Mutex<Vec<Vec<String>>>>,
        secrets: Arc<Mutex<std::collections::HashMap<String, (&'static str, bool)>>>,
        /// Archives whose listing on the lister's thread runs until it is stopped.
        hang: Arc<Mutex<HashSet<String>>>,
    }
    impl FakeArchiver {
        /// Each call, with the password it was given (tests only: never logged).
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn encrypt(&self, archive: &str, password: &'static str, headers: bool) {
            self.secrets
                .lock()
                .unwrap()
                .insert(archive.into(), (password, headers));
        }
        fn call(&self, what: &str, name: &str, password: Option<&archive::Secret>) {
            let call = match password {
                Some(password) => format!("{what} {name} with {}", password.expose()),
                None => format!("{what} {name}"),
            };
            self.calls.lock().unwrap().push(call);
        }
        fn set(&self, archive: &str, unpack: Unpack) {
            self.unpack.lock().unwrap().insert(archive.into(), unpack);
        }
        fn listing(&self, archive: &str, code: i32, stdout: &str, stderr: &str) {
            self.listings.lock().unwrap().insert(
                archive.into(),
                crate::worker::Captured {
                    code: Some(code),
                    stdout: stdout.into(),
                    stderr: stderr.into(),
                },
            );
        }
    }
    impl Archiver for FakeArchiver {
        fn check(&mut self, _: &std::path::Path, formats: &[archive::Format]) -> Result<()> {
            let names: Vec<_> = formats.iter().map(|f| f.name()).collect();
            self.calls
                .lock()
                .unwrap()
                .push(format!("check {}", names.join(" ")));
            ensure!(!self.fail_check, "fixture: 7-Zip does not run");
            Ok(())
        }
        fn list(
            &mut self,
            _: &std::path::Path,
            archive: &std::path::Path,
            password: Option<&archive::Secret>,
        ) -> Result<crate::worker::Captured> {
            let name = filename(archive);
            self.call("list", &name, password);
            if self.missing_tool {
                return Err(anyhow::Error::from(std::io::Error::from(
                    std::io::ErrorKind::NotFound,
                ))
                .context("Cannot run 7z.exe"));
            }
            if let Some((right, headers)) = self.secrets.lock().unwrap().get(&name).copied() {
                let opened = password.is_some_and(|p| p.expose() == right);
                return Ok(if headers && !opened {
                    crate::worker::Captured {
                        code: Some(2),
                        stdout: "Can't open as archive: 1".into(),
                        stderr: format!(
                            "ERROR: {name}\r\nCannot open encrypted archive. Wrong password?\r\n"
                        ),
                    }
                } else {
                    crate::worker::Captured {
                        code: Some(0),
                        stdout:
                            "----------\nPath = photo.png\nFolder = -\nSize = 10\nEncrypted = +\n\n"
                                .into(),
                        stderr: String::new(),
                    }
                });
            }
            Ok(self.listings.lock().unwrap().get(&name).cloned().unwrap_or(
                crate::worker::Captured {
                    code: Some(0),
                    stdout: "----------\nPath = photo.png\nFolder = -\nSize = 10\n\n".into(),
                    stderr: String::new(),
                },
            ))
        }
        fn lister(&self) -> Box<dyn archive::Lister> {
            Box::new(self.clone())
        }
        fn extract(
            &mut self,
            _: &std::path::Path,
            extract: &archive::Extract,
        ) -> Result<Conversion> {
            let name = filename(extract.archive);
            self.call("extract", &name, extract.password);
            self.args.lock().unwrap().push(
                extract
                    .args()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            );
            fs::create_dir_all(extract.target)?;
            if let Some((right, _)) = self.secrets.lock().unwrap().get(&name).copied()
                && extract.password.is_none_or(|p| p.expose() != right)
            {
                // Zip and rar leave partly written files behind a wrong password.
                fs::write(extract.target.join("photo.png"), b"garbage")?;
                return Ok(Conversion::exit_fixture(
                    2,
                    "Enter password (will not be echoed):\r\nERROR: Wrong password : photo.png\r\n",
                ));
            }
            let unpack = self.unpack.lock().unwrap().get(&name).cloned();
            Ok(
                match unpack.unwrap_or(Unpack::Files(vec![("photo.png", b"x")])) {
                    Unpack::Files(files) => {
                        for (relative, bytes) in files {
                            let path = extract.target.join(relative);
                            fs::create_dir_all(path.parent().unwrap())?;
                            fs::write(path, bytes)?;
                        }
                        Conversion::exit_fixture(0, "")
                    }
                    Unpack::Fail(code, stderr) => {
                        fs::write(extract.target.join("partial.bin"), b"partial")?;
                        Conversion::exit_fixture(code, stderr)
                    }
                    Unpack::Hang => {
                        fs::write(extract.target.join("partial.bin"), b"partial")?;
                        Conversion::printing_fixture(" 42% 3 - photo.png\r")
                    }
                    Unpack::Escape => {
                        fs::write(extract.target.join("photo.png"), b"x")?;
                        fs::write(extract.target.parent().unwrap().join("escape.txt"), b"x")?;
                        Conversion::exit_fixture(0, "")
                    }
                },
            )
        }
    }
    /// The inventory's listings answer like `Archiver::list`, but on the lister's thread, and
    /// an archive in `hang` waits there until it is stopped.
    impl archive::Lister for FakeArchiver {
        fn list(
            &mut self,
            tool: &std::path::Path,
            archive: &std::path::Path,
            password: Option<&archive::Secret>,
            stop: &AtomicBool,
        ) -> Result<crate::worker::Captured> {
            if self.hang.lock().unwrap().contains(&filename(archive)) {
                self.call("list", &filename(archive), password);
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(5));
                }
                anyhow::bail!("7z.exe was stopped");
            }
            Archiver::list(self, tool, archive, password)
        }
    }
    /// An actor with a log, the fake 7-Zip and the fake date reader and patch.
    fn archive_actor(root: &std::path::Path, fake: &FakeArchiver) -> (Actor, Receiver<Event>) {
        let (mut a, events) = media_actor(root, &FakeMedia::default());
        a.archiver = Box::new(fake.clone());
        (a, events)
    }
    /// A copy-only Auto-extract setup over `files` (each holding its own name), with an
    /// existing empty output folder.
    fn archive_config(root: &std::path::Path, files: &[&str]) -> Config {
        let input = root.join("in");
        for name in files {
            let path = input.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name.as_bytes()).unwrap();
        }
        fs::create_dir_all(root.join("out")).unwrap();
        Config {
            convert: false,
            auto_extract: true,
            ..config(root)
        }
    }
    fn session(a: &Actor) -> &Session {
        a.session.as_ref().unwrap()
    }
    fn archive_job<'a>(a: &'a Actor, name: &str) -> &'a Job {
        session(a)
            .archives()
            .find(|j| filename(&j.input) == name)
            .unwrap()
    }
    fn planned_outputs(s: &Session) -> Vec<String> {
        let mut outputs: Vec<_> = s
            .jobs
            .iter()
            .filter(|j| j.kind != Kind::Archive)
            .map(|j| {
                j.output
                    .strip_prefix(&s.config.output)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        outputs.sort();
        outputs
    }
    #[test]
    fn extraction_with_a_space_before_the_rar_extension_preserves_the_original_name() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set("Album .rar", Unpack::Files(vec![("photo.png", b"image")]));
        fake.set(
            "Multipart .part1.rar",
            Unpack::Files(vec![("photo.png", b"parts")]),
        );
        let (mut a, _) = archive_actor(root.path(), &fake);
        let names = ["Album .rar", "Multipart .part1.rar", "Multipart .part2.rar"];
        let config = archive_config(root.path(), &names);
        let archived = root.path().join("archived-originals");
        a.command(Command::ExtractArchives {
            config: config.clone(),
            setup: ArchiveSetup {
                archived_originals: archived.clone(),
                start_after_extract: false,
            },
        })
        .unwrap();
        run_until_settled(&mut a);
        assert_eq!(session(&a).state, BatchState::Stopped);
        assert_eq!(
            fs::read(config.input.join("Album/photo.png")).unwrap(),
            b"image"
        );
        assert_eq!(
            fs::read(config.input.join("Multipart/photo.png")).unwrap(),
            b"parts"
        );
        for name in names {
            assert!(!config.input.join(name).exists());
            assert_eq!(fs::read(archived.join(name)).unwrap(), name.as_bytes());
        }
    }

    #[test]
    fn scan_extract_and_start_are_separate_for_multipart_archives() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set(
            "Album.part1.rar",
            Unpack::Files(vec![("photo.png", b"image")]),
        );
        let (mut a, events) = archive_actor(root.path(), &fake);
        let config = archive_config(
            root.path(),
            &[
                "Album.part1.rar",
                "Album.part2.rar",
                "Existing/photo.png",
                "clip.mkv",
            ],
        );
        fs::remove_dir(&config.output).unwrap();
        let archived = root.path().join("archived-originals");

        a.command(Command::ScanInput(config.input.clone())).unwrap();
        let Event::InputScanned { inventory, prompt } = events.try_recv().unwrap() else {
            panic!("Expected input inventory");
        };
        assert!(prompt);
        assert_eq!(
            (
                inventory.archive_sets,
                inventory.top_level_folders,
                inventory.images,
                inventory.videos
            ),
            (1, 1, 1, 1)
        );
        assert_eq!((inventory.image_bytes, inventory.video_bytes), (18, 8));
        assert!(a.session.is_none() && !a.checkpoint.exists());
        assert!(
            !config.output.exists() && !archived.exists() && !config.input.join("Album").exists()
        );
        assert!(a.command(Command::StartBatch(config.clone())).is_err());

        a.command(Command::ExtractArchives {
            config: config.clone(),
            setup: ArchiveSetup {
                archived_originals: archived.clone(),
                start_after_extract: false,
            },
        })
        .unwrap();
        run_until_settled(&mut a);
        assert_eq!(session(&a).state, BatchState::Stopped);
        assert!(!config.output.exists());
        assert_eq!(
            fs::read(config.input.join("Album/photo.png")).unwrap(),
            b"image"
        );
        for file in ["Album.part1.rar", "Album.part2.rar"] {
            assert!(!config.input.join(file).exists());
            assert_eq!(fs::read(archived.join(file)).unwrap(), file.as_bytes());
        }
        let refreshed = events
            .try_iter()
            .filter_map(|event| match event {
                Event::InputScanned {
                    inventory,
                    prompt: false,
                } => Some(inventory),
                _ => None,
            })
            .last()
            .unwrap();
        assert_eq!(
            (
                refreshed.archive_sets,
                refreshed.top_level_folders,
                refreshed.images
            ),
            (0, 2, 2)
        );

        a.command(Command::StartBatch(config.clone())).unwrap();
        let id = a.pending_plan.as_ref().unwrap().0;
        a.command(Command::ConfirmPlan {
            request_id: id,
            accepted: true,
        })
        .unwrap();
        run_until_settled(&mut a);
        assert_eq!(session(&a).state, BatchState::Finished);
        assert_eq!(
            fs::read(config.output.join("Album/photo.png")).unwrap(),
            b"image"
        );
    }

    #[test]
    fn auto_start_waits_for_failed_archive_and_can_retry_it() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set("good.zip", Unpack::Files(vec![("first.png", b"one")]));
        fake.set(
            "bad.zip",
            Unpack::Fail(2, "ERRORS:\r\nUnexpected end of archive"),
        );
        let (mut a, _) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["good.zip", "sub/bad.zip"]);
        let archived = root.path().join("archived-originals");
        a.command(Command::ExtractArchives {
            config: config.clone(),
            setup: ArchiveSetup {
                archived_originals: archived.clone(),
                start_after_extract: true,
            },
        })
        .unwrap();
        run_until_settled(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(session(&a).failed(), 1);
        assert!(!config.input.join("good.zip").exists() && archived.join("good.zip").is_file());
        assert!(config.input.join("sub/bad.zip").is_file());
        assert!(!config.input.join("sub/bad").exists());
        assert!(!archived.join("sub/bad.zip").exists());
        assert!(fs::read_dir(&config.output).unwrap().next().is_none());
        assert!(a.command(Command::Resume).is_err());

        fake.set("bad.zip", Unpack::Files(vec![("second.png", b"two")]));
        a.command(Command::RetryFailed).unwrap();
        run_until_settled(&mut a);
        assert_eq!(session(&a).state, BatchState::Finished);
        assert!(
            !config.input.join("sub/bad.zip").exists() && archived.join("sub/bad.zip").is_file()
        );
        assert_eq!(
            fs::read(config.output.join("sub/bad/second.png")).unwrap(),
            b"two"
        );
    }

    #[test]
    fn an_existing_archived_volume_blocks_the_move_without_overwriting_anything() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set(
            "Album.part1.rar",
            Unpack::Files(vec![("photo.png", b"image")]),
        );
        let (mut a, _) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["Album.part1.rar", "Album.part2.rar"]);
        let archived = root.path().join("archived-originals");
        fs::create_dir(&archived).unwrap();
        fs::write(archived.join("Album.part2.rar"), b"existing").unwrap();
        a.command(Command::ExtractArchives {
            config: config.clone(),
            setup: ArchiveSetup {
                archived_originals: archived.clone(),
                start_after_extract: true,
            },
        })
        .unwrap();
        run_until_settled(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(session(&a).failed(), 1);
        for volume in ["Album.part1.rar", "Album.part2.rar"] {
            assert_eq!(
                fs::read(config.input.join(volume)).unwrap(),
                volume.as_bytes()
            );
        }
        assert_eq!(
            fs::read(archived.join("Album.part2.rar")).unwrap(),
            b"existing"
        );
        assert!(!archived.join("Album.part1.rar").exists());
        assert!(!config.input.join("Album").exists());
    }

    #[test]
    fn interrupted_archive_commit_can_resume_without_reextracting() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        let (mut a, _) = archive_actor(root.path(), &fake);
        let mut config = archive_config(root.path(), &["Album.part1.rar", "Album.part2.rar"]);
        config.output.clear();
        let archived = root.path().join("archived-originals");
        a.command(Command::ExtractArchives {
            config: config.clone(),
            setup: ArchiveSetup {
                archived_originals: archived.clone(),
                start_after_extract: false,
            },
        })
        .unwrap();
        let s = a.session.as_mut().unwrap();
        workspace::create(s).unwrap();
        fs::create_dir(&s.jobs[0].staging).unwrap();
        fs::write(s.jobs[0].staging.join("photo.png"), b"image").unwrap();
        s.jobs[0].state = JobState::Running;
        a.save().unwrap();
        crate::input::commit_archive(session(&a), 0, None).unwrap();

        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.state, BatchState::Paused);
        a.session = None;
        a.command(Command::Start(restored)).unwrap();
        a.command(Command::Resume).unwrap();
        run_until_settled(&mut a);
        assert_eq!(session(&a).state, BatchState::Stopped);
        assert_eq!(
            fs::read(config.input.join("Album/photo.png")).unwrap(),
            b"image"
        );
        assert!(
            archived.join("Album.part1.rar").is_file()
                && archived.join("Album.part2.rar").is_file()
        );
        assert!(
            !config.input.join("Album.part1.rar").exists()
                && !config.input.join("Album.part2.rar").exists()
        );
    }

    #[test]
    fn auto_extract_scan_extracts_then_plans_and_waits_for_start() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set(
            "album.zip",
            Unpack::Files(vec![("photo 2.png", b"two"), ("Sub/info.txt", b"info")]),
        );
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(
            root.path(),
            &["album.zip", "loose.txt", "deeper/nested.zip"],
        );
        a.command(Command::Plan(config)).unwrap();
        let s = session(&a);
        assert!(s.extracting);
        assert_eq!((s.state, s.jobs.len()), (BatchState::Running, 1));
        assert_eq!(fake.calls(), ["check zip"]); // Only because the source has an archive.
        settle(&mut a);
        let s = session(&a);
        assert_eq!(s.state, BatchState::Ready); // Waits for Start after the extraction.
        assert!(!s.extracting);
        assert_eq!(
            fake.calls(),
            ["check zip", "list album.zip", "extract album.zip"]
        );
        assert_eq!(archive_job(&a, "album.zip").state, JobState::Completed);
        assert_eq!(
            planned_outputs(s),
            [
                "album/Sub/info.txt",
                "album/photo 2.png",
                "deeper/nested.zip",
                "loose.txt"
            ]
        );
        // Plan before work: nothing is in the output before Start.
        assert_eq!(fs::read_dir(&s.config.output).unwrap().count(), 0);
        let args = fake.args.lock().unwrap()[0].clone();
        assert!(args.contains(&"-p".to_owned()) && args.contains(&"-y".to_owned()));
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 0));
        let output = s.config.output.clone();
        assert_eq!(fs::read(output.join("album/photo 2.png")).unwrap(), b"two");
        assert_eq!(fs::read(output.join("loose.txt")).unwrap(), b"loose.txt");
        assert!(output.join("deeper/nested.zip").is_file()); // Not extracted: not in the root.
        assert!(!output.join("album.zip").exists()); // The extracted archive is not copied.
        assert!(!workspace::root(&output, s.id, s.version).exists());
        let discovered = records(root.path(), "archive_discovered");
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0]["data"]["format"], "zip");
        let started = records(root.path(), "archive_extraction_started");
        assert_eq!(started[0]["data"]["entries"], 1);
        assert!(
            started[0]["data"]["args"]
                .as_array()
                .unwrap()
                .contains(&json!("-p"))
        );
        let finished = records(root.path(), "archive_extraction_finished");
        assert_eq!(
            (
                finished[0]["data"]["files"].clone(),
                finished[0]["data"]["bytes"].clone()
            ),
            (json!(2), json!(7))
        );
        assert!(finished[0]["data"]["elapsed_ms"].is_u64());
        assert_eq!(
            records(root.path(), "archives_planned")[0]["data"]["files"],
            4
        );
        assert_eq!(
            records(root.path(), "archive_tool_checked")[0]["level"],
            "INFO"
        );
    }
    #[test]
    fn failed_archives_are_visible_items_and_do_not_block_the_batch() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.listing(
            "secret.zip",
            0,
            "----------\nPath = a.jpg\nFolder = -\nSize = 6\nEncrypted = +\n\n",
            "",
        );
        fake.listing(
            "headers.7z",
            2,
            "Can't open as archive: 1",
            "ERROR: headers.7z\r\nCannot open encrypted archive. Wrong password?\r\n",
        );
        fake.set(
            "broken.rar",
            Unpack::Fail(2, "\r\nERRORS:\r\nUnexpected end of archive\r\n"),
        );
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(
            root.path(),
            &[
                "secret.zip",
                "headers.7z",
                "broken.rar",
                "ok.zip",
                "loose.txt",
            ],
        );
        a.command(Command::Plan(config)).unwrap();
        assert_eq!(fake.calls(), ["check rar 7z zip"]);
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
        for (name, class) in [
            ("secret.zip", ArchiveFailure::PasswordRequired),
            ("headers.7z", ArchiveFailure::PasswordRequired),
            ("broken.rar", ArchiveFailure::Corrupt),
        ] {
            let job = archive_job(&a, name);
            assert!(matches!(job.state, JobState::Failed(_)), "{name}");
            assert_eq!(job.failure, Some(class), "{name}");
            assert!(!job.staging.exists(), "{name}: partial folder left");
        }
        // Encrypted archives fail from the listing; 7-Zip never extracts them.
        let calls = fake.calls();
        assert!(!calls.contains(&"extract secret.zip".to_owned()));
        assert!(!calls.contains(&"extract headers.7z".to_owned()));
        assert_eq!(planned_outputs(session(&a)), ["loose.txt", "ok/photo.png"]);
        let failed = records(root.path(), "archive_extraction_failed");
        assert_eq!(failed.len(), 3);
        let broken = failed
            .iter()
            .find(|r| r["data"]["class"] == "Corrupt")
            .unwrap();
        assert_eq!(broken["data"]["exit_code"], 2);
        assert!(
            broken["data"]["stderr_tail"]
                .as_str()
                .unwrap()
                .contains("Unexpected end of archive")
        );
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 3));
        assert!(s.config.output.join("ok/photo.png").is_file());
        assert!(s.config.output.join("loose.txt").is_file());
        // Retry failed can still extract them after the batch finished, so the workspace stays.
        assert_eq!(s.retryable(), 3);
        assert!(workspace::root(&s.config.output, s.id, s.version).exists());
    }
    #[test]
    fn retry_before_start_extracts_failed_archives_again_and_plans_anew() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set(
            "a.zip",
            Unpack::Fail(2, "ERRORS:\r\nUnexpected end of archive"),
        );
        let (mut a, events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["a.zip", "b.zip", "loose.txt"]);
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(planned_outputs(session(&a)), ["b/photo.png", "loose.txt"]);
        assert_eq!(session(&a).retryable(), 1);
        fake.set("a.zip", Unpack::Files(vec![("x.png", b"x")]));
        a.command(Command::RetryFailed).unwrap();
        let s = session(&a);
        assert!(s.extracting);
        assert_eq!(s.state, BatchState::Running);
        assert!(s.jobs.iter().all(|j| j.kind == Kind::Archive));
        settle(&mut a);
        let s = session(&a);
        assert_eq!(s.state, BatchState::Ready);
        assert_eq!(planned_outputs(s), ["a/x.png", "b/photo.png", "loose.txt"]);
        let extracted: Vec<_> = fake
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("extract"))
            .collect();
        // Only the failed archive runs again.
        assert_eq!(
            extracted,
            ["extract a.zip", "extract b.zip", "extract a.zip"]
        );
        assert_eq!(records(root.path(), "archive_retry_replan").len(), 1);
        drop(events);
    }
    #[test]
    fn retrying_one_groups_jobs_requeues_only_its_failed_jobs() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = planned_many(root.path(), 4, 8, Parallel::Fixed(1));
        let failed = JobState::Failed("fixture".into());
        for job in &mut s.jobs[..3] {
            job.state = failed.clone();
        }
        s.jobs[3].state = JobState::Completed;
        fs::create_dir_all(s.jobs[3].output.parent().unwrap()).unwrap();
        fs::write(&s.jobs[3].output, b"published").unwrap();
        s.state = BatchState::Finished;
        s.completion_notified = true;
        let ids: Vec<_> = s.jobs.iter().map(|j| j.id).collect();
        a.session = Some(s);
        let states = |a: &Actor| -> Vec<JobState> {
            session(a).jobs.iter().map(|j| j.state.clone()).collect()
        };
        let last_retry = |root: &std::path::Path| {
            records(root, "command_received")
                .into_iter()
                .rfind(|r| r["data"]["command"] == "retry_failed")
                .unwrap()
        };
        // An ID that is not in the queue is refused, and nothing changes.
        let unknown = vec![ids[0], uuid::Uuid::new_v4()];
        assert!(a.command(Command::RetryFailedJobs(unknown)).is_err());
        assert_eq!(states(&a)[0], failed);
        // The completed job among the IDs is ignored; the other failed job stays failed.
        a.command(Command::RetryFailedJobs(vec![ids[0], ids[2], ids[3]]))
            .unwrap();
        let expected = [
            JobState::Pending,
            failed.clone(),
            JobState::Pending,
            JobState::Completed,
        ];
        assert_eq!(states(&a), expected);
        let s = session(&a);
        assert_eq!(s.state, BatchState::Paused);
        assert!(!s.completion_notified);
        assert_eq!(session::load(&a.checkpoint).unwrap().jobs[1].state, failed);
        let logged = last_retry(root.path());
        assert_eq!(
            (&logged["data"]["scope"], &logged["data"]["jobs"]),
            (&json!("jobs"), &json!(3))
        );
        // Running, it waits for a pause like Retry failed.
        a.session.as_mut().unwrap().state = BatchState::Running;
        let error = a
            .command(Command::RetryFailedJobs(vec![ids[1]]))
            .unwrap_err();
        assert!(
            error.to_string().contains("Pause before retrying"),
            "{error}"
        );
        assert_eq!(states(&a)[1], failed);
        // Retry failed still queues every failed job.
        a.session.as_mut().unwrap().state = BatchState::Paused;
        a.command(Command::RetryFailed).unwrap();
        assert!(states(&a)[..3].iter().all(|s| *s == JobState::Pending));
        assert_eq!(last_retry(root.path())["data"]["scope"], "all");
    }
    #[test]
    fn retrying_one_archive_before_start_appends_its_files_without_planning_anew() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        for name in ["a.zip", "c.zip"] {
            fake.set(
                name,
                Unpack::Fail(2, "ERRORS:\r\nUnexpected end of archive"),
            );
        }
        let (mut a, events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["a.zip", "b.zip", "c.zip", "loose.txt"]);
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!((s.state, s.failed()), (BatchState::Ready, 2));
        assert!(s.replannable());
        let planned = s.jobs.clone();
        fake.set("a.zip", Unpack::Files(vec![("x.png", b"x")]));
        let id = archive_job(&a, "a.zip").id;
        a.command(Command::RetryFailedJobs(vec![id])).unwrap();
        // Retry failed would plan the whole queue anew here; one group keeps the rest as it
        // is and waits for Start.
        let s = session(&a);
        assert!(!s.extracting);
        assert_eq!(s.state, BatchState::Ready);
        assert_eq!(s.jobs.len(), planned.len());
        assert_eq!(archive_job(&a, "a.zip").state, JobState::Pending);
        assert!(matches!(
            archive_job(&a, "c.zip").state,
            JobState::Failed(_)
        ));
        for (before, after) in planned.iter().zip(&s.jobs) {
            assert_eq!((before.id, &before.output), (after.id, &after.output));
        }
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 1));
        assert_eq!(planned_outputs(s), ["a/x.png", "b/photo.png", "loose.txt"]);
        let extracted: Vec<_> = fake
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("extract"))
            .collect();
        assert_eq!(
            extracted,
            [
                "extract a.zip",
                "extract b.zip",
                "extract c.zip",
                "extract a.zip"
            ]
        );
        assert!(records(root.path(), "archive_retry_replan").is_empty());
        assert_eq!(
            records(root.path(), "archive_retry_append")[0]["data"]["archives"],
            1
        );
        drop(events);
    }
    #[test]
    fn retrying_one_archive_of_an_extraction_queue_extracts_only_it() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        for name in ["bad.zip", "worse.zip"] {
            fake.set(
                name,
                Unpack::Fail(2, "ERRORS:\r\nUnexpected end of archive"),
            );
        }
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["bad.zip", "worse.zip"]);
        let archived = root.path().join("archived-originals");
        a.command(Command::ExtractArchives {
            config: config.clone(),
            setup: ArchiveSetup {
                archived_originals: archived.clone(),
                start_after_extract: false,
            },
        })
        .unwrap();
        run_until_settled(&mut a);
        assert_eq!(
            (session(&a).state, session(&a).failed()),
            (BatchState::Ready, 2)
        );
        fake.set("bad.zip", Unpack::Files(vec![("photo.png", b"one")]));
        let id = archive_job(&a, "bad.zip").id;
        a.command(Command::RetryFailedJobs(vec![id])).unwrap();
        // Its extraction pass runs again, for this archive only.
        assert!(session(&a).extracting);
        assert_eq!(session(&a).state, BatchState::Running);
        assert!(matches!(
            archive_job(&a, "worse.zip").state,
            JobState::Failed(_)
        ));
        run_until_settled(&mut a);
        let s = session(&a);
        assert_eq!((s.state, s.failed()), (BatchState::Ready, 1));
        assert_eq!(archive_job(&a, "bad.zip").state, JobState::Completed);
        assert!(archived.join("bad.zip").is_file());
        assert!(config.input.join("worse.zip").is_file());
        let extracted = fake
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("extract"))
            .count();
        assert_eq!(extracted, 3);
    }
    #[test]
    fn pause_waits_for_the_archive_and_force_stop_removes_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set("big.zip", Unpack::Hang);
        let (mut a, events) = archive_actor(root.path(), &fake);
        a.command(Command::Plan(archive_config(
            root.path(),
            &["big.zip", "loose.txt"],
        )))
        .unwrap();
        a.tick().unwrap(); // Dispatches the extraction.
        let staging = archive_job(&a, "big.zip").staging.clone();
        assert_eq!(archive_job(&a, "big.zip").state, JobState::Running);
        assert!(staging.join("partial.bin").is_file());
        let id = archive_job(&a, "big.zip").id;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let progress = loop {
            a.tick().unwrap();
            if let Some(p) = events.try_iter().find_map(|e| match e {
                Event::Progress { job, progress } if job == id => Some(progress),
                _ => None,
            }) {
                break p;
            }
            assert!(std::time::Instant::now() < deadline, "no progress");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(progress.percent, 42.0);
        a.command(Command::Pause).unwrap();
        assert_eq!(session(&a).state, BatchState::Pausing); // Waits for the archive.
        a.command(Command::StopAndRequeue).unwrap();
        assert!(a.active.is_empty());
        assert!(!staging.exists());
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.state, BatchState::Paused);
        assert!(restored.extracting);
        assert_eq!(restored.jobs[0].state, JobState::Pending);
        assert_eq!(records(root.path(), "partial_removed_requeued").len(), 1);
        // Resume extracts it again from the start, then plans.
        fake.set("big.zip", Unpack::Files(vec![("photo.png", b"x")]));
        a.session = Some(restored);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(planned_outputs(session(&a)), ["big/photo.png", "loose.txt"]);

        // Pause during an extraction that finishes: the archive completes, then it pauses.
        let other = tempfile::tempdir().unwrap();
        let (mut a, _events) = archive_actor(other.path(), &fake);
        a.command(Command::Plan(archive_config(other.path(), &["big.zip"])))
            .unwrap();
        a.tick().unwrap();
        a.command(Command::Pause).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!(s.state, BatchState::Paused);
        assert!(s.extracting);
        assert_eq!(s.jobs[0].state, JobState::Completed);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
    }
    #[test]
    fn a_crash_during_extraction_extracts_that_archive_again() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set("big.zip", Unpack::Hang);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        a.command(Command::Plan(archive_config(root.path(), &["big.zip"])))
            .unwrap();
        a.tick().unwrap();
        let checkpoint = session::load(&a.checkpoint).unwrap();
        // The checkpoint said Running; the restore makes it pending, keeping the partial folder.
        assert_eq!(checkpoint.jobs[0].state, JobState::Pending);
        let staging = checkpoint.jobs[0].staging.clone();
        drop(a); // Ends the extractor like a crash would (job object closed).
        assert!(staging.join("partial.bin").is_file());
        fake.set("big.zip", Unpack::Files(vec![("photo.png", b"x")]));
        let (mut a, _events) = archive_actor(root.path(), &fake);
        a.command(Command::Start(checkpoint)).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
        assert!(!staging.join("partial.bin").exists()); // Removed before extracting again.
        assert!(staging.join("photo.png").is_file());
    }
    /// The question the engine asked about the tools, from the events so far.
    fn tools_required(events: &Receiver<Event>) -> (uuid::Uuid, Vec<ToolNeed>) {
        events
            .try_iter()
            .find_map(|e| match e {
                Event::ToolsRequired { request_id, needs } => Some((request_id, needs)),
                _ => None,
            })
            .expect("no ToolsRequired event")
    }
    #[test]
    fn the_scan_checks_7zip_only_for_archives_and_asks_when_it_fails() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver {
            fail_check: true,
            ..FakeArchiver::default()
        };
        let (mut a, events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["a.zip", "b.txt"]);
        a.command(Command::Plan(config.clone())).unwrap();
        let (request_id, needs) = tools_required(&events);
        assert_eq!(
            needs,
            [ToolNeed {
                tool: Tool::SevenZip,
                files: 1,
                path: "7z".into(),
                error: "fixture: 7-Zip does not run".into()
            }]
        );
        assert!(a.session.is_none());
        assert!(!root.path().join(".batch-mover-temp").exists());
        assert_eq!(
            records(root.path(), "archive_tool_checked")[0]["level"],
            "ERROR"
        );
        assert_eq!(records(root.path(), "tools_required").len(), 1);
        // Cancel: nothing is planned or created.
        a.command(Command::AnswerTools {
            request_id,
            answer: ToolAnswer::Cancel,
        })
        .unwrap();
        assert!(events.try_iter().any(|e| matches!(e, Event::PlanCancelled)));
        assert!(a.session.is_none() && a.pending_tools.is_none());
        assert!(!root.path().join(".batch-mover-temp").exists());
        // Off, or on without archives in the root: no check at all.
        a.command(Command::Plan(Config {
            auto_extract: false,
            ..config
        }))
        .unwrap();
        assert_eq!(session(&a).jobs.len(), 2);
        let other = tempfile::tempdir().unwrap();
        let (mut b, _events) = archive_actor(other.path(), &fake);
        b.command(Command::Plan(archive_config(other.path(), &["sub/a.zip"])))
            .unwrap();
        assert!(!session(&b).extracting);
        assert_eq!(fake.calls(), ["check zip"]);
    }
    /// A source with a video and an image, a preset, and an existing output, with
    /// HandBrakeCLI at `handbrake`.
    fn video_config(root: &std::path::Path, handbrake: &std::path::Path) -> Config {
        let input = root.join("in");
        fs::create_dir_all(&input).unwrap();
        fs::write(input.join("clip.mp4"), b"source video").unwrap();
        image::RgbImage::from_fn(30, 20, |x, y| image::Rgb([x as u8, y as u8, 80]))
            .save(input.join("photo.png"))
            .unwrap();
        fs::create_dir_all(root.join("out")).unwrap();
        let preset = root.join("preset.json");
        fs::write(&preset, br#"{"PresetList":[{"PresetName":"Fixture"}]}"#).unwrap();
        Config {
            preset,
            handbrake: handbrake.into(),
            ..config(root)
        }
    }
    /// HandBrakeCLI "works" when the file exists; counts the runs.
    static HANDBRAKE_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn existing_handbrake(path: &std::path::Path) -> Result<String> {
        HANDBRAKE_RUNS.fetch_add(1, Ordering::Relaxed);
        ensure!(path.is_file(), "fixture: {} cannot be run", path.display());
        Ok("1.11.2".into())
    }
    /// A batch file standing in for HandBrakeCLI: `-i <input> -o <staging> …` copies the
    /// source to the staging file, as an encode that keeps no date.
    #[cfg(windows)]
    fn handbrake_stand_in(folder: &std::path::Path) -> PathBuf {
        let path = folder.join("HandBrakeCLI.bat");
        fs::write(
            &path,
            "@echo off\r\ncopy /b %2 %4 >nul\r\nexit /b %errorlevel%\r\n",
        )
        .unwrap();
        path
    }
    #[test]
    fn a_scan_with_videos_asks_for_handbrake_and_creates_nothing_until_answered() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        a.handbrake_check = existing_handbrake;
        let missing = root.path().join("nowhere").join("HandBrakeCLI.exe");
        let config = video_config(root.path(), &missing);
        a.command(Command::Plan(config.clone())).unwrap();
        let (request_id, needs) = tools_required(&events);
        assert_eq!(needs.len(), 1);
        assert_eq!((needs[0].tool, needs[0].files), (Tool::HandBrake, 1));
        assert_eq!(needs[0].path, missing);
        assert!(needs[0].error.contains("cannot be run"), "{:?}", needs[0]);
        assert!(a.session.is_none());
        assert!(!root.path().join("out").join(".batch-mover-temp").exists());
        assert!(!root.path().join(".batch-mover-temp").exists());
        assert_eq!(
            records(root.path(), "handbrake_tool_checked")[0]["level"],
            "ERROR"
        );
        // While the question is open no other scan starts, and a stale answer is refused.
        assert!(a.command(Command::Plan(config.clone())).is_err());
        assert!(
            a.command(Command::AnswerTools {
                request_id: uuid::Uuid::new_v4(),
                answer: ToolAnswer::Continue
            })
            .is_err()
        );
        // Located (or downloaded): the scan goes on with that path, without asking again.
        let located = root.path().join("tools").join("HandBrakeCLI.exe");
        fs::create_dir_all(located.parent().unwrap()).unwrap();
        fs::write(&located, b"fixture").unwrap();
        a.command(Command::AnswerTools {
            request_id,
            answer: ToolAnswer::Retry {
                handbrake: located.clone(),
                sevenzip: "7z".into(),
            },
        })
        .unwrap();
        let s = session(&a);
        assert_eq!(s.config.handbrake, located);
        assert_eq!(s.state, BatchState::Ready);
        assert!(s.jobs.iter().all(|j| j.state == JobState::Pending));
        assert_eq!(
            records(root.path(), "tools_answered")[0]["data"]["answer"],
            "retry"
        );
        // The next scan of the same file does not run it again.
        let runs = HANDBRAKE_RUNS.load(Ordering::Relaxed);
        a.command(Command::CloseQueue).unwrap();
        a.command(Command::Plan(Config {
            handbrake: located,
            ..config
        }))
        .unwrap();
        assert_eq!(HANDBRAKE_RUNS.load(Ordering::Relaxed), runs);
        // Images alone need no HandBrakeCLI.
        let images = tempfile::tempdir().unwrap();
        let (mut b, events) = media_actor(images.path(), &FakeMedia::default());
        b.handbrake_check = |_| anyhow::bail!("fixture: must not run");
        b.command(Command::Plan(planned(images.path()).config))
            .unwrap();
        assert!(
            session(&b)
                .jobs
                .iter()
                .all(|j| j.state == JobState::Pending)
        );
        assert!(
            !events
                .try_iter()
                .any(|e| matches!(e, Event::ToolsRequired { .. }))
        );
    }
    #[test]
    #[cfg(windows)]
    fn continue_without_videos_plans_them_failed_and_retry_converts_them_once_handbrake_is_set_up()
    {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        a.handbrake_check = existing_handbrake;
        let missing = root.path().join("nowhere").join("HandBrakeCLI.exe");
        a.command(Command::Plan(video_config(root.path(), &missing)))
            .unwrap();
        let (request_id, _) = tools_required(&events);
        a.command(Command::AnswerTools {
            request_id,
            answer: ToolAnswer::Continue,
        })
        .unwrap();
        let state = |a: &Actor, name: &str| {
            session(a)
                .jobs
                .iter()
                .find(|j| filename(&j.input) == name)
                .unwrap()
                .state
                .clone()
        };
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(
            state(&a, "clip.mp4"),
            JobState::Failed(HANDBRAKE_NOT_SET_UP.into())
        );
        assert!(HANDBRAKE_NOT_SET_UP.starts_with("HandBrakeCLI is not set up"));
        assert_eq!(state(&a, "photo.png"), JobState::Pending);
        assert_eq!(
            records(root.path(), "tool_skipped_at_scan")[0]["data"]["failed"],
            1
        );
        // Retry before Start queues the video again and keeps waiting for Start.
        a.command(Command::RetryFailed).unwrap();
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(state(&a, "clip.mp4"), JobState::Pending);
        // Started without the tool: the image converts, the video fails the same way.
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Finished);
        assert_eq!(state(&a, "photo.png"), JobState::Completed);
        assert_eq!(
            state(&a, "clip.mp4"),
            JobState::Failed(HANDBRAKE_NOT_SET_UP.into())
        );
        // Setup installs HandBrakeCLI: the batch takes the path, Retry failed converts it.
        let tool = handbrake_stand_in(root.path());
        a.command(Command::SetTools {
            handbrake: tool.clone(),
            sevenzip: "7z".into(),
        })
        .unwrap();
        assert_eq!(session(&a).config.handbrake, tool);
        assert_eq!(
            session::load(&a.checkpoint).unwrap().config.handbrake,
            tool,
            "checkpointed"
        );
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Finished);
        assert_eq!(state(&a, "clip.mp4"), JobState::Completed);
        let video = session(&a)
            .jobs
            .iter()
            .find(|j| filename(&j.input) == "clip.mp4")
            .unwrap();
        assert_eq!(fs::read(&video.output).unwrap(), b"source video");
    }
    #[test]
    fn continue_without_7zip_fails_the_archives_and_retry_extracts_them_once_it_works() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver {
            fail_check: true,
            ..FakeArchiver::default()
        };
        let (mut a, events) = archive_actor(root.path(), &fake);
        a.command(Command::Plan(archive_config(
            root.path(),
            &["a.zip", "b.txt"],
        )))
        .unwrap();
        let (request_id, needs) = tools_required(&events);
        assert_eq!(needs[0].tool, Tool::SevenZip);
        a.command(Command::AnswerTools {
            request_id,
            answer: ToolAnswer::Continue,
        })
        .unwrap();
        settle(&mut a);
        // The archive is a visible failed item (as when 7-Zip cannot start), the rest is
        // planned without it.
        let archive = archive_job(&a, "a.zip");
        assert_eq!(archive.state, JobState::Failed(SEVENZIP_NOT_SET_UP.into()));
        assert_eq!(
            archive.failure,
            Some(crate::model::ArchiveFailure::ToolMissing)
        );
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(planned_outputs(session(&a)), ["b.txt"]);
        assert!(!fake.calls().iter().any(|c| c.starts_with("extract")));
        // 7-Zip set up: Retry failed extracts the archive and plans the queue anew.
        let mut working = fake.clone();
        working.fail_check = false;
        a.archiver = Box::new(working);
        a.command(Command::SetTools {
            handbrake: "HandBrakeCLI".into(),
            sevenzip: root.path().join("7z.exe"),
        })
        .unwrap();
        a.command(Command::RetryFailed).unwrap();
        settle(&mut a);
        assert_eq!(archive_job(&a, "a.zip").state, JobState::Completed);
        assert_eq!(session(&a).config.sevenzip, root.path().join("7z.exe"));
        assert_eq!(planned_outputs(session(&a)), ["a/photo.png", "b.txt"]);
    }
    #[test]
    fn videos_extracted_from_archives_without_handbrake_are_failed_with_a_notice() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set("a.zip", Unpack::Files(vec![("clip.mp4", b"video")]));
        let (mut a, events) = archive_actor(root.path(), &fake);
        a.handbrake_check = |_| anyhow::bail!("fixture: no HandBrakeCLI");
        let preset = root.path().join("preset.json");
        fs::write(&preset, br#"{"PresetList":[{"PresetName":"Fixture"}]}"#).unwrap();
        let config = Config {
            convert: true,
            preset,
            ..archive_config(root.path(), &["a.zip"])
        };
        // No video in the source: the scan does not ask.
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        let events: Vec<Event> = events.try_iter().collect();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::ToolsRequired { .. }))
        );
        let video = session(&a)
            .jobs
            .iter()
            .find(|j| j.kind == Kind::Video)
            .unwrap();
        assert_eq!(video.state, JobState::Failed(HANDBRAKE_NOT_SET_UP.into()));
        assert_eq!(session(&a).state, BatchState::Ready);
        assert!(events.iter().any(
            |e| matches!(e, Event::Notice(text) if text.starts_with("1 video need") || text.contains("need HandBrakeCLI"))
        ));
        assert_eq!(
            records(root.path(), "handbrake_missing_videos_failed")[0]["data"]["failed"],
            1
        );
    }
    #[test]
    fn a_converting_plan_reports_non_media_files_and_moving_them_rescans_input() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let input = root.path().join("in");
        fs::create_dir_all(input.join("Album")).unwrap();
        fs::create_dir_all(root.path().join("out")).unwrap();
        fs::write(
            input.join("Album/still.gif"),
            crate::image_convert::test_gif(1),
        )
        .unwrap();
        fs::write(input.join("Album/notes.txt"), b"notes").unwrap();
        fs::write(input.join("Album/Thumbs.db"), b"db").unwrap();
        a.command(Command::Plan(config(root.path()))).unwrap();
        settle(&mut a);
        assert!(events.try_iter().any(|e| matches!(
            &e,
            Event::Notice(text) if text.starts_with("1 file is not an image or video")
                && text.contains("txt ×1")
        )));
        let logged = records(root.path(), "non_media_left_out");
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0]["data"]["count"], 1);

        // Moving is refused while that queue is paused, then works once it is closed.
        let archived = root.path().join("archived");
        let archive_others = Command::ArchiveOthers {
            input: input.clone(),
            archived: archived.clone(),
            from_queue: false,
        };
        a.session.as_mut().unwrap().state = BatchState::Paused;
        assert!(a.command(archive_others).is_err());
        a.command(Command::CloseQueue).unwrap();
        settle(&mut a);
        a.command(Command::ArchiveOthers {
            input: input.clone(),
            archived: archived.clone(),
            from_queue: false,
        })
        .unwrap();
        // The command only starts the move; the engine collects it on a later tick.
        assert!(a.moving.is_some());
        settle(&mut a);
        assert_eq!(
            fs::read(archived.join("Album/notes.txt")).unwrap(),
            b"notes"
        );
        assert!(input.join("Album/Thumbs.db").exists());
        let events: Vec<_> = events.try_iter().collect();
        assert!(events.iter().any(|e| matches!(
            e,
            Event::MoveProgress {
                total: 1,
                bytes_total: 0 | 5,
                ..
            }
        )));
        let finished = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    Event::MoveFinished {
                        moved: 1,
                        kept: 0,
                        stopped: false
                    }
                )
            })
            .expect("MoveFinished");
        let notice = events
            .iter()
            .position(|e| matches!(e, Event::Notice(text) if text == "Moved 1 file to Archived originals."))
            .expect("notice");
        let scanned = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    Event::InputScanned { inventory, prompt: false } if inventory.others.is_empty()
                )
            })
            .expect("Input scanned again");
        assert!(finished < notice && notice < scanned);
        let logged = &records(root.path(), "non_media_archived")[0]["data"];
        assert_eq!(
            (&logged["moved"], &logged["stopped"]),
            (&json!(1), &json!(false))
        );
        assert_eq!(
            records(root.path(), "non_media_move_started")[0]["data"]["files"],
            1
        );
    }
    /// Input with `count` text files of 1 KiB, and Archived originals beside it.
    fn other_files(root: &std::path::Path, count: usize) -> (PathBuf, PathBuf) {
        let input = root.join("in");
        fs::create_dir_all(input.join("Docs")).unwrap();
        for n in 0..count {
            fs::write(input.join(format!("Docs/note {n:03}.txt")), [b'x'; 1024]).unwrap();
        }
        (input, root.join("archived"))
    }
    #[test]
    fn moving_reports_progress_keeps_collisions_and_refuses_other_work_meanwhile() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let (input, archived) = other_files(root.path(), 3);
        fs::create_dir_all(archived.join("Docs")).unwrap();
        fs::write(archived.join("Docs/note 001.txt"), b"older").unwrap();
        a.command(Command::ArchiveOthers {
            input: input.clone(),
            archived: archived.clone(),
            from_queue: false,
        })
        .unwrap();
        // Scanning, planning, starting and a second move wait for this one.
        let refused = [
            Command::ScanInput(input.clone()),
            Command::Plan(config(root.path())),
            Command::StartBatch(config(root.path())),
            Command::ArchiveOthers {
                input: input.clone(),
                archived: archived.clone(),
                from_queue: false,
            },
            Command::Resume,
            Command::RetryFailed,
            Command::RetryFailedJobs(Vec::new()),
        ];
        for command in refused {
            let name = command.name();
            let error = a.command(command).expect_err(name);
            assert!(
                format!("{error:#}").contains("Wait until the files have been moved"),
                "{name}: {error:#}"
            );
        }
        assert!(a.session.is_none(), "nothing was planned");
        settle(&mut a);
        let events: Vec<_> = events.try_iter().collect();
        let progress: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                Event::MoveProgress {
                    done,
                    total,
                    bytes_done,
                    bytes_total,
                    ..
                } => Some((*done, *total, *bytes_done, *bytes_total)),
                _ => None,
            })
            .collect();
        assert!(!progress.is_empty());
        assert!(progress.iter().all(|p| p.1 == 3));
        assert_eq!(progress.last(), Some(&(3, 3, 3072, 3072)));
        assert!(
            progress.windows(2).all(|w| w[0] != w[1]),
            "only changes are sent: {progress:?}"
        );
        assert!(events.iter().any(|e| matches!(
            e,
            Event::MoveFinished {
                moved: 2,
                kept: 1,
                stopped: false
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Notice(text) if text.starts_with("Moved 2 files to Archived originals. 1 file stayed in Input, e.g. ")
                && text.contains("note 001.txt")
                && text.contains("already exists")
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::InputScanned { inventory, prompt: false } if inventory.others.len() == 1
        )));
        assert_eq!(
            fs::read(archived.join("Docs/note 001.txt")).unwrap(),
            b"older"
        );
        assert!(input.join("Docs/note 001.txt").exists());
        let logged = &records(root.path(), "non_media_archived")[0];
        assert_eq!(logged["level"], "WARN");
        assert_eq!(logged["data"]["kept_count"], 1);
        // Once the move has ended, a scan works again.
        a.command(Command::ScanInput(input.clone())).unwrap();
    }
    #[test]
    fn stop_move_finishes_the_current_file_and_leaves_the_rest_in_input() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let (input, archived) = other_files(root.path(), 200);
        a.command(Command::ArchiveOthers {
            input: input.clone(),
            archived: archived.clone(),
            from_queue: false,
        })
        .unwrap();
        a.command(Command::StopMove).unwrap();
        settle(&mut a);
        let events: Vec<_> = events.try_iter().collect();
        let Some((moved, kept)) = events.iter().find_map(|e| match e {
            Event::MoveFinished {
                moved,
                kept,
                stopped: true,
            } => Some((*moved, *kept)),
            _ => None,
        }) else {
            panic!("no stopped MoveFinished: the move ended before the stop");
        };
        assert_eq!(moved + kept, 200);
        assert!(kept > 0);
        // Every file is whole in exactly one place.
        let left = fs::read_dir(input.join("Docs")).unwrap().count();
        let gone = fs::read_dir(archived.join("Docs")).map_or(0, |d| d.count());
        assert_eq!((left, gone), (kept, moved));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Notice(text) if text.starts_with("Stopped after moving") && text.ends_with(": Stopped")
        )));
        let logged = &records(root.path(), "non_media_archived")[0]["data"];
        assert_eq!(logged["stopped"], true);
        assert_eq!(logged["kept_count"], kept);
        assert!(logged["kept"].as_array().unwrap().len() <= 50);
        // Stop without a move changes nothing.
        a.command(Command::StopMove).unwrap();
    }
    #[test]
    fn a_ready_queue_moves_the_files_it_left_out_and_checkpoints_the_shorter_list() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let (input, archived) = other_files(root.path(), 3);
        fs::write(
            input.join("Docs/photo.gif"),
            crate::image_convert::test_gif(1),
        )
        .unwrap();
        fs::create_dir_all(root.path().join("out")).unwrap();
        fs::create_dir_all(archived.join("Docs")).unwrap();
        fs::write(archived.join("Docs/note 002.txt"), b"older").unwrap();
        a.command(Command::Plan(config(root.path()))).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!(
            (s.state, s.jobs.len(), s.skipped.len()),
            (BatchState::Ready, 1, 3)
        );
        // A file added to Input since the plan is not the queue's: it stays.
        fs::write(input.join("Docs/later.txt"), b"later").unwrap();
        let _ = events.try_iter().count();
        a.command(Command::ArchiveOthers {
            // Ignored: the queue's own Input is used.
            input: root.path().join("elsewhere"),
            archived: archived.clone(),
            from_queue: true,
        })
        .unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!(s.state, BatchState::Ready, "the plan is unchanged");
        assert_eq!(s.jobs.len(), 1);
        assert_eq!(s.skipped, [PathBuf::from("Docs").join("note 002.txt")]);
        assert_eq!(session::load(&a.checkpoint).unwrap().skipped, s.skipped);
        assert!(archived.join("Docs/note 000.txt").is_file());
        assert!(archived.join("Docs/note 001.txt").is_file());
        assert_eq!(
            fs::read(archived.join("Docs/note 002.txt")).unwrap(),
            b"older"
        );
        assert!(input.join("Docs/later.txt").exists());
        assert!(input.join("Docs/photo.gif").exists());
        let events: Vec<_> = events.try_iter().collect();
        assert!(events.iter().any(|e| matches!(
            e,
            Event::MoveFinished {
                moved: 2,
                kept: 1,
                stopped: false
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Snapshot(s) if s.skipped.len() == 1
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Notice(text) if text.starts_with("Moved 2 files to Archived originals.")
        )));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::InputScanned { .. })),
            "the queue stays on screen"
        );
        assert_eq!(
            records(root.path(), "non_media_move_started")[0]["data"]["source"],
            "queue"
        );
        // The queue can start as planned.
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
    }
    /// Tick until the thread of `Command::InspectDrop` has answered.
    fn inspected(a: &mut Actor, events: &Receiver<Event>) -> Event {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            a.tick().unwrap();
            if let Some(event) = events
                .try_iter()
                .find(|e| matches!(e, Event::DropInspected { .. }))
            {
                return event;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the drop was not inspected"
            );
            thread::yield_now();
        }
    }
    #[test]
    fn dropped_files_and_folders_move_into_input_and_input_is_scanned_again() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let (input, drop) = (root.path().join("in"), root.path().join("drop"));
        fs::create_dir_all(input.join("A")).unwrap();
        fs::write(input.join("A/inside.jpg"), b"in").unwrap();
        fs::write(input.join("taken.jpg"), b"old").unwrap();
        fs::create_dir_all(drop.join("Album/sub")).unwrap();
        fs::write(drop.join("loose.txt"), b"12345").unwrap();
        fs::write(drop.join("Album/x.jpg"), b"xx").unwrap();
        fs::write(drop.join("Album/sub/y.jpg"), b"yyy").unwrap();
        fs::write(drop.join("taken.jpg"), b"new").unwrap();
        let items = vec![
            drop.join("loose.txt"),
            drop.join("Album"),
            drop.join("taken.jpg"),
            input.join("A/inside.jpg"),
            root.path().to_owned(),
        ];
        a.command(Command::InspectDrop {
            items: items.clone(),
            input: input.clone(),
        })
        .unwrap();
        let Event::DropInspected {
            request_id,
            files,
            bytes,
            folders,
            cross_volume,
            collisions,
            rejected,
        } = inspected(&mut a, &events)
        else {
            unreachable!()
        };
        assert_eq!((files, bytes, folders, cross_volume), (3, 10, 2, false));
        assert_eq!(collisions, [drop.join("taken.jpg")]);
        let reasons: Vec<_> = rejected
            .iter()
            .map(|(path, why)| (path.clone(), why.as_str()))
            .collect();
        assert_eq!(
            reasons,
            [
                (input.join("A/inside.jpg"), "It is already inside Input"),
                (
                    root.path().to_owned(),
                    "It contains Input, and a folder cannot move into itself"
                )
            ]
        );
        // Only the drop that was inspected moves.
        let error = a
            .command(Command::MoveIntoInput {
                request_id: uuid::Uuid::new_v4(),
                items: items.clone(),
                input: input.clone(),
            })
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("no longer current"),
            "{error:#}"
        );
        a.command(Command::MoveIntoInput {
            request_id,
            items,
            input: input.clone(),
        })
        .unwrap();
        assert!(a.moving.is_some() && a.dropping.is_none());
        settle(&mut a);
        assert_eq!(fs::read(input.join("Album/sub/y.jpg")).unwrap(), b"yyy");
        assert_eq!(fs::read(input.join("Album/x.jpg")).unwrap(), b"xx");
        assert_eq!(fs::read(input.join("loose.txt")).unwrap(), b"12345");
        assert!(!drop.join("Album").exists() && !drop.join("loose.txt").exists());
        assert_eq!(fs::read(input.join("taken.jpg")).unwrap(), b"old");
        assert_eq!(fs::read(drop.join("taken.jpg")).unwrap(), b"new");
        assert!(input.join("A/inside.jpg").exists());
        let events: Vec<_> = events.try_iter().collect();
        assert!(events.iter().any(|e| matches!(
            e,
            Event::MoveProgress {
                into_input: true,
                ..
            }
        )));
        let finished = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    Event::MoveFinished {
                        moved: 3,
                        kept: 3,
                        stopped: false
                    }
                )
            })
            .expect("MoveFinished");
        let notice = events
            .iter()
            .position(|e| matches!(e, Event::Notice(text)
                if text.starts_with("Moved 3 files into Input. 3 items stayed where they were, e.g. ")
                    && text.contains("Input already has")))
            .expect("notice");
        let scanned = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    Event::InputScanned { inventory, prompt: false }
                        if inventory.images == 4 && inventory.others.len() == 1
                )
            })
            .expect("Input scanned again");
        assert!(finished < notice && notice < scanned);
        let started = &records(root.path(), "drop_move_started")[0]["data"];
        assert_eq!(
            (
                &started["files"],
                &started["bytes"],
                &started["cross_volume"],
                &started["item_count"]
            ),
            (&json!(3), &json!(10), &json!(false), &json!(5))
        );
        let logged = &records(root.path(), "drop_move_finished")[0];
        assert_eq!(logged["level"], "WARN");
        assert_eq!(
            (
                &logged["data"]["moved"],
                &logged["data"]["kept_count"],
                &logged["data"]["stopped"]
            ),
            (&json!(3), &json!(3), &json!(false))
        );
    }
    #[test]
    fn dropped_items_do_not_move_while_a_queue_is_open_or_without_an_input_folder() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let input = root.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(root.path().join("out")).unwrap();
        fs::write(input.join("photo.gif"), crate::image_convert::test_gif(1)).unwrap();
        fs::write(root.path().join("dropped.txt"), b"x").unwrap();
        let items = vec![root.path().join("dropped.txt")];
        let error = a
            .command(Command::InspectDrop {
                items: items.clone(),
                input: root.path().join("missing"),
            })
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("Input folder does not exist"),
            "{error:#}"
        );
        a.command(Command::Plan(config(root.path()))).unwrap();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Ready);
        let refused = [
            Command::InspectDrop {
                items: items.clone(),
                input: input.clone(),
            },
            Command::MoveIntoInput {
                request_id: uuid::Uuid::new_v4(),
                items,
                input: input.clone(),
            },
        ];
        for command in refused {
            let name = command.name();
            let error = a.command(command).expect_err(name);
            assert!(
                format!("{error:#}")
                    .contains("Close the current queue before moving files into Input"),
                "{name}: {error:#}"
            );
        }
        assert!(a.dropping.is_none() && a.moving.is_none());
        assert!(root.path().join("dropped.txt").exists());
    }
    #[test]
    fn stop_move_leaves_the_dropped_files_not_moved_yet_where_they_are() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let (input, drop) = (root.path().join("in"), root.path().join("drop"));
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(&drop).unwrap();
        let items: Vec<PathBuf> = (0..200)
            .map(|n| drop.join(format!("note {n:03}.txt")))
            .collect();
        for item in &items {
            fs::write(item, [b'x'; 1024]).unwrap();
        }
        a.command(Command::InspectDrop {
            items: items.clone(),
            input: input.clone(),
        })
        .unwrap();
        let Event::DropInspected {
            request_id,
            files: 200,
            ..
        } = inspected(&mut a, &events)
        else {
            panic!("200 files to move");
        };
        a.command(Command::MoveIntoInput {
            request_id,
            items,
            input: input.clone(),
        })
        .unwrap();
        // Nothing that reads Input runs while it changes.
        let error = a.command(Command::ScanInput(input.clone())).unwrap_err();
        assert!(
            format!("{error:#}").contains("Wait until the files have been moved into Input"),
            "{error:#}"
        );
        a.command(Command::StopMove).unwrap();
        settle(&mut a);
        let events: Vec<_> = events.try_iter().collect();
        let Some((moved, kept)) = events.iter().find_map(|e| match e {
            Event::MoveFinished {
                moved,
                kept,
                stopped: true,
            } => Some((*moved, *kept)),
            _ => None,
        }) else {
            panic!("no stopped MoveFinished: the move ended before the stop");
        };
        assert_eq!(moved + kept, 200);
        assert!(kept > 0);
        // Every file is whole in exactly one place.
        let left = fs::read_dir(&drop).unwrap().count();
        let gone = fs::read_dir(&input).unwrap().count();
        assert_eq!((left, gone), (kept, moved));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Notice(text) if text.starts_with("Stopped after moving") && text.ends_with(": Stopped.")
        )));
        let logged = &records(root.path(), "drop_move_finished")[0]["data"];
        assert_eq!(logged["stopped"], true);
        assert_eq!(logged["kept_count"], kept);
        assert!(logged["kept"].as_array().unwrap().len() <= 50);
    }
    #[test]
    fn an_animated_gif_is_copied_unchanged_with_a_notice_and_a_log() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let input = root.path().join("in");
        fs::create_dir_all(&input).unwrap();
        fs::create_dir_all(root.path().join("out")).unwrap();
        let animated = crate::image_convert::test_gif(2);
        fs::write(input.join("moving.gif"), &animated).unwrap();
        fs::write(input.join("still.gif"), crate::image_convert::test_gif(1)).unwrap();
        a.command(Command::Plan(config(root.path()))).unwrap();
        settle(&mut a);
        assert!(events.try_iter().any(|e| matches!(
            &e,
            Event::Notice(text) if text.starts_with("1 animated GIF will be copied unchanged")
        )));
        let logged = records(root.path(), "animated_gifs_copied");
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0]["data"]["count"], 1);
        let path = logged[0]["data"]["paths"][0].as_str().unwrap();
        assert!(path.ends_with(r"in\moving.gif"), "{path}");
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Finished);
        assert_eq!(session(&a).failed(), 0);
        let out = root.path().join("out");
        assert_eq!(fs::read(out.join("moving.gif")).unwrap(), animated);
        assert!(out.join("still.jpg").is_file());
        assert!(!out.join("still.gif").exists());
    }
    #[test]
    fn a_video_started_without_handbrake_fails_as_not_set_up() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = planned_video(root.path());
        s.config.handbrake = root.path().join("gone").join("HandBrakeCLI.exe");
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(job(&a).state, JobState::Failed(HANDBRAKE_NOT_SET_UP.into()));
    }
    #[test]
    fn a_missing_tool_links_escapes_and_a_full_disk_fail_the_archive() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.listing(
            "links.tar",
            0,
            "----------\nPath = good.txt\nFolder = -\nSize = 1\n\nPath = up\nFolder = -\nSize = 2\nSymbolic Link = ..\n\n",
            "",
        );
        fake.listing(
            "huge.7z",
            0,
            "----------\nPath = huge.bin\nFolder = -\nSize = 1000000000000000000\n\n",
            "",
        );
        fake.set("escape.zip", Unpack::Escape);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(
            root.path(),
            &["links.tar", "huge.7z", "escape.zip", "fine.zip"],
        );
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        let message = |name| match &archive_job(&a, name).state {
            JobState::Failed(m) => m.clone(),
            other => panic!("{name}: {other:?}"),
        };
        assert_eq!(
            archive_job(&a, "links.tar").failure,
            Some(ArchiveFailure::Corrupt)
        );
        assert!(
            message("links.tar").contains("links (up)"),
            "{}",
            message("links.tar")
        );
        assert_eq!(
            archive_job(&a, "huge.7z").failure,
            Some(ArchiveFailure::Other)
        );
        assert!(message("huge.7z").contains("Not enough free space"));
        assert_eq!(
            archive_job(&a, "escape.zip").failure,
            Some(ArchiveFailure::Corrupt)
        );
        assert!(message("escape.zip").contains("escape.txt"));
        let extracted = archive_job(&a, "escape.zip")
            .staging
            .parent()
            .unwrap()
            .to_path_buf();
        assert!(!extracted.join("escape.txt").exists());
        assert_eq!(archive_job(&a, "fine.zip").state, JobState::Completed);
        let calls = fake.calls();
        assert!(!calls.contains(&"extract links.tar".to_owned()));
        assert!(!calls.contains(&"extract huge.7z".to_owned()));
        let space = records(root.path(), "archive_space_check_failed");
        assert_eq!(space[0]["data"]["needed"], 1_000_000_000_000_000_000u64);
        assert_eq!(planned_outputs(session(&a)), ["fine/photo.png"]);

        let other = tempfile::tempdir().unwrap();
        let missing = FakeArchiver {
            missing_tool: true,
            ..FakeArchiver::default()
        };
        let (mut a, _events) = archive_actor(other.path(), &missing);
        a.command(Command::Plan(archive_config(
            other.path(),
            &["a.zip", "b.txt"],
        )))
        .unwrap();
        settle(&mut a);
        assert_eq!(
            archive_job(&a, "a.zip").failure,
            Some(ArchiveFailure::ToolMissing)
        );
        assert_eq!(session(&a).state, BatchState::Ready);
    }
    #[test]
    fn a_stalled_extraction_is_stopped_and_fails() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set("stuck.zip", Unpack::Hang);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        a.stall_timeout = Duration::from_millis(400);
        a.command(Command::Plan(archive_config(
            root.path(),
            &["stuck.zip", "b.txt"],
        )))
        .unwrap();
        settle(&mut a);
        let job = archive_job(&a, "stuck.zip");
        assert_eq!(job.failure, Some(ArchiveFailure::Other));
        let JobState::Failed(message) = &job.state else {
            panic!("expected a failure")
        };
        assert!(message.contains("wrote no output"), "{message}");
        assert!(!job.staging.exists());
        assert_eq!(session(&a).state, BatchState::Ready);
    }
    #[test]
    fn volumes_of_a_set_are_one_archive_and_never_copied() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(
            root.path(),
            &["v.part1.rar", "v.part2.rar", "v.part3.rar", "loose.txt"],
        );
        a.command(Command::Plan(config)).unwrap();
        assert_eq!(session(&a).jobs.len(), 1);
        settle(&mut a);
        assert_eq!(
            fake.calls(),
            ["check rar", "list v.part1.rar", "extract v.part1.rar"]
        );
        assert_eq!(planned_outputs(session(&a)), ["loose.txt", "v/photo.png"]);
        let consumed = records(root.path(), "archive_volume_consumed");
        assert_eq!(consumed.len(), 2);
        assert_eq!(
            records(root.path(), "archive_discovered")[0]["data"]["volumes"],
            3
        );
    }
    #[test]
    fn a_plan_error_after_extraction_discards_the_extracted_files() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["a.zip"]);
        // An existing output where an extracted file goes: no overwrite, so the plan fails.
        fs::create_dir_all(root.path().join("out/a")).unwrap();
        fs::write(root.path().join("out/a/photo.png"), b"existing").unwrap();
        a.command(Command::Plan(config)).unwrap();
        let request_id = a.pending_plan.as_ref().unwrap().0; // The output is not empty.
        a.command(Command::ConfirmPlan {
            request_id,
            accepted: true,
        })
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let error = loop {
            assert!(std::time::Instant::now() < deadline, "no error");
            match a.tick() {
                Err(error) => break format!("{error:#}"),
                Ok(()) => thread::sleep(Duration::from_millis(10)),
            }
        };
        assert!(error.contains("already exists"), "{error}");
        assert!(error.contains("extracted files were discarded"), "{error}");
        let s = session(&a);
        assert_eq!(s.state, BatchState::Stopped);
        assert!(s.extracting);
        assert_eq!(s.jobs[0].state, JobState::Pending);
        assert!(!workspace::root(&s.config.output, s.id, s.version).exists());
        assert_eq!(
            fs::read(root.path().join("out/a/photo.png")).unwrap(),
            b"existing"
        );
    }
    #[test]
    fn edit_setup_returns_an_extracted_queue_to_before_its_extraction() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        let (mut a, _events) = archive_actor(root.path(), &fake);
        a.command(Command::Plan(archive_config(
            root.path(),
            &["a.zip", "b.txt"],
        )))
        .unwrap();
        settle(&mut a);
        assert_eq!(session(&a).jobs.len(), 3);
        a.command(Command::CloseQueue).unwrap();
        let s = session(&a);
        assert_eq!(s.state, BatchState::Stopped);
        assert!(s.extracting);
        assert_eq!(s.jobs.len(), 1);
        assert_eq!(s.jobs[0].state, JobState::Pending);
        assert!(!workspace::root(&s.config.output, s.id, s.version).exists());
        // A restored copy of it extracts again on Resume.
        let restored = session::load(&a.checkpoint).unwrap();
        let other = tempfile::tempdir().unwrap();
        let (mut b, _events) = archive_actor(other.path(), &fake);
        b.command(Command::Start(restored)).unwrap();
        b.command(Command::Resume).unwrap();
        settle(&mut b);
        assert_eq!(session(&b).state, BatchState::Ready);
        assert_eq!(planned_outputs(session(&b)), ["a/photo.png", "b.txt"]);
    }
    /// The vault of an `archive_config` batch: `vault.json` in the test's folder.
    fn write_vault(root: &std::path::Path, passwords: &[&str]) {
        let passwords: Vec<_> = passwords.iter().map(|p| archive::Secret::new(*p)).collect();
        vault::save(&root.join("vault.json"), &passwords).unwrap();
    }
    /// Everything the engine wrote: the logs and the checkpoint.
    fn written(a: &Actor, root: &std::path::Path) -> String {
        let mut text = String::new();
        for file in fs::read_dir(root.join("logs")).unwrap() {
            text.push_str(&fs::read_to_string(file.unwrap().path()).unwrap());
        }
        text.push_str(&fs::read_to_string(&a.checkpoint).unwrap());
        text
    }
    fn failure_message(job: &Job) -> String {
        match &job.state {
            JobState::Failed(message) => message.clone(),
            other => panic!("{}: {other:?}", filename(&job.input)),
        }
    }
    #[test]
    fn encrypted_archives_try_no_password_then_each_vault_password_in_order() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("entries.zip", "pw-right", false);
        fake.encrypt("headers.7z", "pw-right", true);
        write_vault(root.path(), &["pw-wrong", "pw-right", "pw-unused"]);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["entries.zip", "headers.7z", "plain.zip"]);
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
        for name in ["entries.zip", "headers.7z"] {
            let job = archive_job(&a, name);
            assert_eq!(
                (&job.state, job.attempts),
                (&JobState::Completed, 3),
                "{name}"
            );
        }
        assert_eq!(archive_job(&a, "plain.zip").attempts, 1);
        // Legacy order, stopping at the first that works. Encrypted entries show in the
        // listing, so nothing is extracted without a password; with encrypted headers each
        // wrong password already fails at the listing.
        let calls: Vec<_> = fake
            .calls()
            .into_iter()
            .filter(|c| !c.contains("plain.zip") && !c.starts_with("check"))
            .collect();
        assert_eq!(
            calls,
            [
                "list entries.zip",
                "list entries.zip with pw-wrong",
                "extract entries.zip with pw-wrong",
                "list entries.zip with pw-right",
                "extract entries.zip with pw-right",
                "list headers.7z",
                "list headers.7z with pw-wrong",
                "list headers.7z with pw-right",
                "extract headers.7z with pw-right",
            ]
        );
        // The password goes to stdin: never an argument, and no empty -p beside it.
        let args = fake.args.lock().unwrap().clone();
        assert!(args.iter().flatten().all(|a| !a.contains("pw-")));
        assert_eq!(
            args.iter().filter(|a| a.contains(&"-p".to_owned())).count(),
            1
        );
        let failed: Vec<_> = records(root.path(), "archive_attempt_failed")
            .iter()
            .map(|r| {
                let d = &r["data"];
                (
                    d["attempt"].clone(),
                    d["attempts"].clone(),
                    d["stage"].clone(),
                )
            })
            .collect();
        assert_eq!(
            failed,
            [
                (json!(1), json!(4), json!("listing")),
                (json!(2), json!(4), json!("extraction")),
                (json!(1), json!(4), json!("listing")),
                (json!(2), json!(4), json!("listing")),
            ]
        );
        let finished = records(root.path(), "archive_extraction_finished");
        assert_eq!(
            (
                finished[0]["data"]["attempt"].clone(),
                finished[0]["data"]["attempts"].clone()
            ),
            (json!(3), json!(4))
        );
        assert_eq!(
            planned_outputs(session(&a)),
            ["entries/photo.png", "headers/photo.png", "plain/photo.png"]
        );
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 0));
        // The wrong password's partial file was removed before the next attempt.
        assert_eq!(
            fs::read(s.config.output.join("entries/photo.png")).unwrap(),
            b"x"
        );
        let text = written(&a, root.path());
        for password in ["pw-wrong", "pw-right", "pw-unused"] {
            assert!(!text.contains(password), "{password} was written");
        }
    }
    #[test]
    fn when_no_password_works_the_archive_fails_with_the_count_only() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("secret.zip", "pw-right", false);
        fake.encrypt("headers.rar", "pw-right", true);
        // A duplicate and an empty entry are not tried.
        write_vault(root.path(), &["pw-one", "pw-two", "pw-one", ""]);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["secret.zip", "headers.rar", "plain.zip"]);
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        for name in ["secret.zip", "headers.rar"] {
            let job = archive_job(&a, name);
            assert_eq!(
                job.failure,
                Some(ArchiveFailure::PasswordRequired),
                "{name}"
            );
            assert_eq!(job.attempts, 3, "{name}");
            let message = failure_message(job);
            assert!(
                message.contains("none of 2 vault passwords worked"),
                "{message}"
            );
            assert!(!message.contains("pw-"), "{message}");
            assert!(!job.staging.exists(), "{name}");
        }
        // The other archives and files go on.
        assert_eq!(archive_job(&a, "plain.zip").state, JobState::Completed);
        assert_eq!(session(&a).state, BatchState::Ready);
        let failed = records(root.path(), "archive_extraction_failed");
        assert_eq!(failed[0]["data"]["attempts"], 3);
        assert_eq!(failed[0]["data"]["vault_passwords"], 4);
        assert!(!written(&a, root.path()).contains("pw-"));
        // An empty vault, and one that cannot be read: one attempt, and the reason.
        for (vault_text, expected) in [
            ("{\"passwords\": []}", "password vault is empty"),
            ("{\"passwords\": [\"pw-right\" ", "could not be read"),
        ] {
            let other = tempfile::tempdir().unwrap();
            fs::create_dir_all(other.path()).unwrap();
            fs::write(other.path().join("vault.json"), vault_text).unwrap();
            let (mut b, _events) = archive_actor(other.path(), &fake);
            let config = archive_config(other.path(), &["secret.zip", "plain.zip"]);
            b.command(Command::Plan(config)).unwrap();
            settle(&mut b);
            let job = archive_job(&b, "secret.zip");
            let message = failure_message(job);
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("pw-right"), "{message}");
            assert_eq!(job.attempts, 1);
            // An unreadable vault does not keep other archives from extracting.
            assert_eq!(archive_job(&b, "plain.zip").state, JobState::Completed);
            assert!(!written(&b, other.path()).contains("pw-right"));
        }
    }
    #[test]
    fn an_unreadable_vault_is_reported_at_the_scan_without_its_contents() {
        let fake = FakeArchiver::default();
        let notices = |events: &Receiver<Event>| -> Vec<String> {
            events
                .try_iter()
                .filter_map(|e| match e {
                    Event::Notice(message) => Some(message),
                    _ => None,
                })
                .collect()
        };
        // Broken JSON: the scan goes on, with a notice and a WARN record naming the problem.
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path()).unwrap();
        fs::write(
            root.path().join("vault.json"),
            "{\"passwords\": [\"pw-secret\" ",
        )
        .unwrap();
        let (mut a, events) = archive_actor(root.path(), &fake);
        a.command(Command::Plan(archive_config(
            root.path(),
            &["a.zip", "b.txt"],
        )))
        .unwrap();
        let found = notices(&events);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("Archive password vault can't be read: "),
            "{found:?}"
        );
        assert!(found[0].contains("not valid JSON"), "{found:?}");
        assert!(
            found[0].ends_with("Archives that need a password will fail until it is fixed."),
            "{found:?}"
        );
        assert!(!found[0].contains("pw-secret"));
        let logged = records(root.path(), "archive_vault_unreadable");
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0]["level"], "WARN");
        assert_eq!(logged[0]["data"]["archives"], 1);
        assert!(
            logged[0]["data"]["error"]
                .as_str()
                .unwrap()
                .contains("not valid JSON")
        );
        assert!(session(&a).extracting);
        settle(&mut a);
        assert_eq!(archive_job(&a, "a.zip").state, JobState::Completed);
        assert!(!written(&a, root.path()).contains("pw-secret"));
        // A missing vault is an empty one, a valid vault is fine, and a batch without an
        // archive that takes a password does not read it.
        for (vault_text, files) in [
            (None, &["a.zip"][..]),
            (Some("{\"passwords\": [\"pw-one\"]}"), &["a.zip"][..]),
            (Some("not json"), &["a.tar.gz", "b.txt"][..]),
            (Some("not json"), &["b.txt"][..]),
        ] {
            let other = tempfile::tempdir().unwrap();
            if let Some(text) = vault_text {
                fs::write(other.path().join("vault.json"), text).unwrap();
            }
            let (mut b, events) = archive_actor(other.path(), &fake);
            b.command(Command::Plan(archive_config(other.path(), files)))
                .unwrap();
            assert!(notices(&events).is_empty(), "{files:?}");
            assert!(records(other.path(), "archive_vault_unreadable").is_empty());
        }
    }
    #[test]
    fn a_damaged_archive_ends_the_attempts() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.set(
            "broken.zip",
            Unpack::Fail(2, "\r\nERRORS:\r\nUnexpected end of archive\r\n"),
        );
        // The second vault password opens it, then the data is damaged: Corrupt, although
        // 7-Zip printed its password prompt, and the third password is never tried.
        fake.encrypt("late.7z", "pw-two", false);
        fake.set(
            "late.7z",
            Unpack::Fail(
                2,
                "Enter password (will not be echoed):\r\nERROR: Data Error : photo.png\r\n",
            ),
        );
        write_vault(root.path(), &["pw-one", "pw-two", "pw-three"]);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["broken.zip", "late.7z", "loose.txt"]);
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        let broken = archive_job(&a, "broken.zip");
        assert_eq!(
            (broken.failure, broken.attempts),
            (Some(ArchiveFailure::Corrupt), 1)
        );
        let late = archive_job(&a, "late.7z");
        assert_eq!(
            (late.failure, late.attempts),
            (Some(ArchiveFailure::Corrupt), 3)
        );
        let calls = fake.calls();
        assert_eq!(
            calls.iter().filter(|c| c.contains("broken.zip")).count(),
            2, // One listing and one extraction, without a password.
        );
        assert!(!calls.iter().any(|c| c.contains("pw-three")), "{calls:?}");
        assert_eq!(session(&a).state, BatchState::Ready);
    }
    #[test]
    fn a_password_that_worked_goes_first_but_only_in_this_app_session() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("secret.zip", "pw-two", false);
        write_vault(root.path(), &["pw-one", "pw-two"]);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["secret.zip", "loose.txt"]);
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        assert_eq!(archive_job(&a, "secret.zip").attempts, 3);
        // Edit setup discards the extraction; a restored queue extracts it again, and the
        // password that worked goes first.
        a.command(Command::CloseQueue).unwrap();
        let restored = session::load(&a.checkpoint).unwrap();
        fake.calls.lock().unwrap().clear();
        a.command(Command::Start(restored.clone())).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(
            fake.calls(),
            [
                "list secret.zip with pw-two",
                "extract secret.zip with pw-two"
            ]
        );
        assert_eq!(archive_job(&a, "secret.zip").attempts, 1);
        assert!(!written(&a, root.path()).contains("pw-two"));
        // A new engine, as after an app restart, knows nothing and tries the whole order.
        let other = tempfile::tempdir().unwrap();
        let (mut b, _events) = archive_actor(other.path(), &fake);
        fake.calls.lock().unwrap().clear();
        b.command(Command::Start(restored)).unwrap();
        b.command(Command::Resume).unwrap();
        settle(&mut b);
        assert_eq!(fake.calls().len(), 5);
        assert_eq!(fake.calls()[0], "list secret.zip");
        assert_eq!(archive_job(&b, "secret.zip").attempts, 3);
        // A password removed from the vault is not tried, even though it worked.
        write_vault(root.path(), &["pw-one"]);
        a.command(Command::CloseQueue).unwrap();
        let restored = session::load(&a.checkpoint).unwrap();
        fake.calls.lock().unwrap().clear();
        a.command(Command::Start(restored)).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert!(!fake.calls().iter().any(|c| c.contains("pw-two")));
        assert_eq!(
            archive_job(&a, "secret.zip").failure,
            Some(ArchiveFailure::PasswordRequired)
        );
    }
    #[test]
    fn force_stop_during_a_password_attempt_requeues_the_archive() {
        // Encrypted headers: the listing proves the password before 7-Zip extracts, so it is
        // tried first after the stop.
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("headers.7z", "pw-two", true);
        fake.encrypt("entries.zip", "pw-two", false);
        fake.set("headers.7z", Unpack::Hang);
        fake.set("entries.zip", Unpack::Hang);
        write_vault(root.path(), &["pw-one", "pw-two"]);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["entries.zip", "headers.7z"]);
        a.command(Command::Plan(config)).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        // entries.zip: the listing, pw-one fails, then pw-two runs until stopped.
        while fake.calls().last().map(String::as_str) != Some("extract entries.zip with pw-two") {
            a.tick().unwrap();
            assert!(std::time::Instant::now() < deadline, "{:?}", fake.calls());
            thread::sleep(Duration::from_millis(10));
        }
        let staging = archive_job(&a, "entries.zip").staging.clone();
        assert!(staging.join("partial.bin").is_file());
        a.command(Command::StopAndRequeue).unwrap();
        assert!(a.active.is_empty() && a.extraction.is_none());
        assert!(!staging.exists());
        let s = session(&a);
        assert_eq!(s.state, BatchState::Paused);
        assert_eq!(archive_job(&a, "entries.zip").state, JobState::Pending);
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.jobs[0].state, JobState::Pending);
        assert!(!written(&a, root.path()).contains("pw-"));
        // Entries only prove the password when the extraction ends, so the whole order
        // runs again; headers.7z is stopped while its proven password extracts.
        fake.set("entries.zip", Unpack::Files(vec![("photo.png", b"x")]));
        fake.calls.lock().unwrap().clear();
        a.command(Command::Resume).unwrap();
        while fake.calls().last().map(String::as_str) != Some("extract headers.7z with pw-two") {
            a.tick().unwrap();
            assert!(std::time::Instant::now() < deadline, "{:?}", fake.calls());
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fake.calls()[0], "list entries.zip");
        assert_eq!(archive_job(&a, "entries.zip").attempts, 3);
        a.command(Command::StopAndRequeue).unwrap();
        fake.set("headers.7z", Unpack::Files(vec![("photo.png", b"x")]));
        fake.calls.lock().unwrap().clear();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(
            fake.calls(),
            [
                "list headers.7z with pw-two",
                "extract headers.7z with pw-two"
            ]
        );
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(records(root.path(), "partial_removed_requeued").len(), 2);
    }
    #[test]
    fn adding_a_password_retries_nothing_until_retry_failed() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("secret.zip", "pw", false);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        a.command(Command::Plan(archive_config(
            root.path(),
            &["secret.zip", "loose.txt"],
        )))
        .unwrap();
        settle(&mut a);
        assert_eq!(session(&a).need_password(), 1);
        let calls = fake.calls().len();
        assert_eq!(
            vault::add(&root.path().join("vault.json"), "pw").unwrap(),
            vault::Added::Added(1)
        );
        for _ in 0..5 {
            a.tick().unwrap();
        }
        assert_eq!(fake.calls().len(), calls);
        assert_eq!(session(&a).state, BatchState::Ready);
        assert!(matches!(
            archive_job(&a, "secret.zip").state,
            JobState::Failed(_)
        ));
        a.command(Command::RetryFailed).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Ready);
        assert_eq!(archive_job(&a, "secret.zip").attempts, 2);
        assert_eq!(
            planned_outputs(session(&a)),
            ["loose.txt", "secret/photo.png"]
        );
    }
    /// A batch whose `Secret.zip` needs a password the vault does not have yet, beside an
    /// archive, a source album and a root file, with Re-organize and Rename on.
    fn finished_without_password(
        root: &std::path::Path,
        fake: &FakeArchiver,
        encrypted: bool,
    ) -> Actor {
        if encrypted {
            fake.encrypt("Secret.zip", "pw", false);
        }
        fake.set(
            "Secret.zip",
            Unpack::Files(vec![
                ("b 10.png", b"10"),
                ("b 2.png", b"2"),
                ("Sub/c.png", b"c"),
            ]),
        );
        fake.set(
            "open.zip",
            Unpack::Files(vec![("x 2.png", b"x2"), ("x 1.png", b"x1")]),
        );
        let (mut a, _events) = archive_actor(root, fake);
        let config = Config {
            reorganize: true,
            rename: true,
            ..archive_config(
                root,
                &[
                    "Secret.zip",
                    "open.zip",
                    "Album/a 10.txt",
                    "Album/a 2.txt",
                    "root.txt",
                ],
            )
        };
        a.command(Command::Plan(config)).unwrap();
        settle(&mut a);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        a
    }
    #[test]
    fn retry_after_the_batch_finished_appends_only_that_archives_files() {
        // The outputs a whole plan gives these files when nothing is encrypted.
        let reference = tempfile::tempdir().unwrap();
        let plain = FakeArchiver::default();
        let full = finished_without_password(reference.path(), &plain, false);
        let expected = planned_outputs(session(&full));
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        let mut a = finished_without_password(root.path(), &fake, true);
        let s = session(&a);
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 1));
        let before: Vec<_> = s
            .jobs
            .iter()
            .filter(|j| j.kind != Kind::Archive)
            .map(|j| (j.id, j.output.clone()))
            .collect();
        assert_eq!(before.len(), 5);
        assert!(workspace::root(&s.config.output, s.id, s.version).exists()); // Kept for it.
        vault::add(&root.path().join("vault.json"), "pw").unwrap();
        a.command(Command::RetryFailed).unwrap();
        let s = session(&a);
        assert_eq!(s.state, BatchState::Paused);
        assert_eq!(archive_job(&a, "Secret.zip").state, JobState::Pending);
        assert_eq!(s.jobs.len(), 7); // Nothing is planned before it is extracted.
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 0));
        // The earlier jobs keep their outputs; the archive's files come after them, in its
        // folder, with the names and numbers a whole plan gives them.
        for (id, output) in &before {
            let job = s.jobs.iter().find(|j| j.id == *id).unwrap();
            assert_eq!((&job.output, &job.state), (output, &JobState::Completed));
        }
        let secret = archive_job(&a, "Secret.zip").id;
        assert!(s.jobs[7..].iter().all(|j| j.archive == Some(secret)));
        assert_eq!(s.jobs.len(), 10);
        assert_eq!(planned_outputs(s), expected);
        let output = s.config.output.clone();
        assert_eq!(fs::read(output.join("Secret/Secret 1.png")).unwrap(), b"2");
        assert_eq!(fs::read(output.join("Secret/Secret 3.png")).unwrap(), b"c");
        assert_eq!(
            fs::read(output.join("Album/Album 1.txt")).unwrap(),
            b"Album/a 2.txt"
        );
        assert!(!workspace::root(&output, s.id, s.version).exists());
        let appended = records(root.path(), "archive_files_appended");
        assert_eq!(
            (appended.len(), appended[0]["data"]["files"].clone()),
            (1, json!(3))
        );
        assert_eq!(
            records(root.path(), "archive_retry_append")[0]["data"]["archives"],
            1
        );
        // The grown queue is what the checkpoint holds.
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.jobs.len(), 10);
        assert_eq!(
            restored
                .jobs
                .iter()
                .filter(|j| j.archive == Some(secret))
                .count(),
            3
        );
        assert!(!written(&a, root.path()).contains("\"pw\""));
    }
    #[test]
    fn a_retried_archive_extracts_before_the_remaining_files_of_a_paused_batch() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("secret.zip", "pw", false);
        fake.set(
            "secret.zip",
            Unpack::Files(vec![("p1.png", b"1"), ("p2.png", b"2")]),
        );
        let (mut a, _events) = archive_actor(root.path(), &fake);
        a.command(Command::Plan(archive_config(
            root.path(),
            &["secret.zip", "a.txt", "b.txt", "c.txt"],
        )))
        .unwrap();
        settle(&mut a);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap(); // a.txt starts.
        a.command(Command::Pause).unwrap();
        settle(&mut a);
        assert_eq!(session(&a).state, BatchState::Paused);
        assert!(!session(&a).replannable());
        vault::add(&root.path().join("vault.json"), "pw").unwrap();
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        // Archive jobs come first, so it extracts before b.txt and c.txt.
        assert_eq!(a.active.first().map(|(i, _)| *i), Some(0));
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while archive_job(&a, "secret.zip").state != JobState::Completed {
            a.tick().unwrap();
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let s = session(&a);
        assert_eq!(s.jobs.len(), 6);
        // Force stop and a restore of the grown queue: it finishes from the checkpoint.
        a.command(Command::StopAndRequeue).unwrap();
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.jobs.len(), 6);
        let other = tempfile::tempdir().unwrap();
        let (mut b, _events) = archive_actor(other.path(), &fake);
        b.command(Command::Start(restored)).unwrap();
        b.command(Command::Resume).unwrap();
        settle(&mut b);
        let s = session(&b);
        assert_eq!(
            (s.state, s.failed(), s.completed()),
            (BatchState::Finished, 0, 6)
        );
        for name in ["a.txt", "b.txt", "c.txt", "secret/p1.png", "secret/p2.png"] {
            assert!(s.config.output.join(name).is_file(), "{name}");
        }
    }
    #[test]
    fn an_appended_group_never_overwrites_what_the_output_holds_now() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("secret.zip", "pw", false);
        let (mut a, _events) = archive_actor(root.path(), &fake);
        a.command(Command::Plan(archive_config(
            root.path(),
            &["secret.zip", "loose.txt"],
        )))
        .unwrap();
        settle(&mut a);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        // Something arrived in the archive's reserved folder after the scan.
        let output = session(&a).config.output.clone();
        fs::create_dir_all(output.join("secret")).unwrap();
        fs::write(output.join("secret/photo.png"), b"arrived meanwhile").unwrap();
        vault::add(&root.path().join("vault.json"), "pw").unwrap();
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = session(&a);
        assert_eq!((s.state, s.jobs.len()), (BatchState::Finished, 2));
        let job = archive_job(&a, "secret.zip");
        assert_eq!(job.failure, Some(ArchiveFailure::Other));
        let message = failure_message(job);
        assert!(
            message.contains("could not be added to the queue"),
            "{message}"
        );
        assert!(message.contains("already exists"), "{message}");
        assert!(!job.staging.exists());
        assert_eq!(
            fs::read(output.join("secret/photo.png")).unwrap(),
            b"arrived meanwhile"
        );
        assert_eq!(fs::read(output.join("loose.txt")).unwrap(), b"loose.txt");
    }

    // ---- Parallel image and copy jobs, checkpoint throttling, crash recovery ----

    /// `n` PNG images of `size`×`size` (half in "A", half in "B") planned with `parallel`.
    fn planned_many(root: &std::path::Path, n: usize, size: u32, parallel: Parallel) -> Session {
        let input = root.join("in");
        for i in 0..n {
            let folder = input.join(if i % 2 == 0 { "A" } else { "B" });
            fs::create_dir_all(&folder).unwrap();
            image::RgbImage::from_fn(size, size, |x, y| {
                image::Rgb([(x + i as u32) as u8, y as u8, 80])
            })
            .save(folder.join(format!("{i:02}.png")))
            .unwrap();
        }
        fs::create_dir_all(root.join("out")).unwrap();
        planner::plan(Config {
            resolution: [64, 64],
            parallel,
            ..config(root)
        })
        .unwrap()
    }
    /// The logged events of `names`, in order, with their job IDs.
    fn timeline(root: &std::path::Path, names: &[&str]) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(root.join("logs")).unwrap() {
            for line in fs::read_to_string(entry.unwrap().path()).unwrap().lines() {
                let r: serde_json::Value = serde_json::from_str(line).unwrap();
                if names.contains(&r["event"].as_str().unwrap()) {
                    found.push((
                        r["sequence"].as_u64().unwrap(),
                        r["event"].as_str().unwrap().to_owned(),
                        r["job_id"].as_str().unwrap_or("").to_owned(),
                    ));
                }
            }
        }
        found.sort();
        found.into_iter().map(|(_, e, j)| (e, j)).collect()
    }
    fn states(a: &Actor) -> Vec<JobState> {
        a.session
            .as_ref()
            .unwrap()
            .jobs
            .iter()
            .map(|j| j.state.clone())
            .collect()
    }
    #[test]
    fn images_run_side_by_side_up_to_a_fixed_limit_in_plan_order() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let s = planned_many(root.path(), 6, 120, Parallel::Fixed(3));
        let ids: Vec<String> = s.jobs.iter().map(|j| j.id.to_string()).collect();
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        // One tick starts three, the first three of the plan.
        assert_eq!(
            a.active.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
            [0, 1, 2]
        );
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 6));
        // Never more than three in flight, and they started in plan order.
        let started = records(root.path(), "job_started");
        assert!(
            started
                .iter()
                .all(|r| r["data"]["in_flight"].as_u64().unwrap() <= 3)
        );
        let order: Vec<_> = started
            .iter()
            .map(|r| r["job_id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(order, ids);
        // Output names come from the plan, whatever order the files finish in.
        for job in &s.jobs {
            assert!(job.output.is_file(), "{}", job.output.display());
        }
        let limit = records(root.path(), "parallel_limit_changed");
        assert_eq!(
            (
                limit[0]["data"]["mode"].as_str(),
                limit[0]["data"]["to"].as_u64()
            ),
            (Some("Fixed"), Some(3))
        );
    }
    #[test]
    fn a_video_waits_for_the_images_in_flight_and_runs_alone() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = planned_many(root.path(), 4, 64, Parallel::Fixed(8));
        // Turn the third job (B/01) into a video; HandBrake does not exist, so it fails
        // as soon as it starts, which is all the order needs.
        let video = 2;
        s.jobs[video].kind = Kind::Video;
        let ids: Vec<String> = s.jobs.iter().map(|j| j.id.to_string()).collect();
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        // The two images before the video start; the video and the image after it wait.
        assert_eq!(a.active.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(states(&a)[video], JobState::Pending);
        assert_eq!(states(&a)[3], JobState::Pending);
        settle(&mut a);
        let events = timeline(
            root.path(),
            &["job_started", "job_start_failed", "conversion_staged"],
        );
        let at = |event: &str, job: usize| {
            events
                .iter()
                .position(|(e, j)| e == event && *j == ids[job])
                .unwrap()
        };
        // The video started once both images were collected, and before the last image.
        let video_at = at("job_start_failed", video);
        assert!(at("conversion_staged", 0) < video_at && at("conversion_staged", 1) < video_at);
        assert!(video_at < at("job_started", 3));
        assert!(matches!(states(&a)[video], JobState::Failed(_)));
        assert_eq!(a.session.as_ref().unwrap().completed(), 3);
    }
    #[test]
    fn auto_takes_its_limit_from_the_load_and_drops_it_when_other_programs_need_the_cpu() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let sampler = FakeSampler::default();
        a.sampler = Box::new(sampler.clone());
        let load = |other: f64, own: f64| parallel::Load {
            system: (other + own) / 12.0,
            own: own / 12.0,
            available_memory: 16 << 30,
            total_memory: 32 << 30,
        };
        // Other programs keep 8 of 12 processors busy when the run starts: 4 at once.
        sampler.loads.lock().unwrap().push(load(8.0, 0.0));
        let s = planned_many(root.path(), 8, 120, Parallel::Auto);
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        assert_eq!((a.limit(), a.active.len()), (4, 4));
        // The load spikes: the limit drops at once; running jobs are not stopped.
        sampler.loads.lock().unwrap().push(load(11.5, 0.5));
        a.sampled = None;
        a.tick().unwrap();
        assert_eq!(a.limit(), 1);
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().completed(), 8);
        let changes = records(root.path(), "parallel_limit_changed");
        let reasons: Vec<_> = changes
            .iter()
            .map(|r| {
                (
                    r["data"]["reason"].as_str().unwrap().to_owned(),
                    r["data"]["to"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            reasons[..2],
            [("start".into(), 4), ("other_load".into(), 1)]
        );
        assert!(changes[1]["data"]["other_load_percent"].as_f64().unwrap() > 90.0);
        assert!(changes[1]["data"]["available_memory_mb"].as_u64().is_some());
        // After the drop no more than one job was started while others ran.
        let started = records(root.path(), "job_started");
        assert!(started[4..].iter().all(|r| r["data"]["in_flight"] == 1));
    }
    #[test]
    fn a_job_that_would_exceed_the_memory_budget_waits_but_one_always_runs() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let sampler = FakeSampler::default();
        // 1.2 GiB free of 8: 0.2 GiB above the 1 GiB reserve.
        *sampler.memory.lock().unwrap() = Some((1228 << 20, 8 << 30));
        a.sampler = Box::new(sampler.clone());
        let s = planned_many(root.path(), 4, 64, Parallel::Fixed(4));
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        // Each image is estimated at about 16 MiB: twelve would fit, so all four start.
        assert_eq!(a.active.len(), 4);
        settle(&mut a);
        // Now only 20 MiB above the reserve: one at a time, never none.
        *sampler.memory.lock().unwrap() = Some((1044 << 20, 8 << 30));
        let root = tempfile::tempdir().unwrap();
        let (mut b, _events) = media_actor(root.path(), &FakeMedia::default());
        b.sampler = Box::new(sampler.clone());
        b.session = Some(planned_many(root.path(), 4, 64, Parallel::Fixed(4)));
        b.command(Command::Resume).unwrap();
        b.tick().unwrap();
        assert_eq!(b.active.len(), 1);
        settle(&mut b);
        assert_eq!(b.session.as_ref().unwrap().completed(), 4);
        let started = records(root.path(), "job_started");
        assert!(started.iter().all(|r| r["data"]["in_flight"] == 1));
        // Logged once per wait, not once per tick.
        let waits = records(root.path(), "parallel_memory_wait");
        assert!((1..=3).contains(&waits.len()), "{}", waits.len());
    }
    #[test]
    fn pause_waits_for_every_job_in_flight_and_checkpoints_them_all() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        a.save_interval = Duration::from_secs(3600); // Only transitions are written.
        a.session = Some(planned_many(root.path(), 6, 120, Parallel::Fixed(3)));
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        assert_eq!(a.active.len(), 3);
        a.command(Command::Pause).unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Pausing);
        settle(&mut a);
        let expected = [vec![JobState::Staged; 3], vec![JobState::Pending; 3]].concat();
        assert_eq!(states(&a), expected);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);
        // The checkpoint has all three, although the throttle held back their own writes.
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(
            restored
                .jobs
                .iter()
                .map(|j| j.state.clone())
                .collect::<Vec<_>>(),
            expected
        );
    }
    #[test]
    fn force_stop_cancels_every_job_in_flight_and_requeues_them() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = planned_many(root.path(), 4, 64, Parallel::Fixed(3));
        workspace::create(&s).unwrap();
        s.state = BatchState::Running;
        let mut staging = Vec::new();
        for (index, job) in s.jobs[..3].iter_mut().enumerate() {
            job.state = JobState::Running;
            staging.push(job.staging.clone());
            a.active
                .push((index, Conversion::unfinished_image_fixture(&job.staging)));
        }
        a.session = Some(s);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !staging.iter().all(|p| p.exists()) {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let started = std::time::Instant::now();
        a.command(Command::StopAndRequeue).unwrap();
        // Asked to stop together: one fixture step, not three in a row.
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(a.active.is_empty() && a.reserved.is_empty());
        assert!(staging.iter().all(|p| !p.exists()));
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.state, BatchState::Paused);
        assert!(restored.jobs.iter().all(|j| j.state == JobState::Pending));
        assert_eq!(records(root.path(), "partial_removed_requeued").len(), 3);
        // Resume converts them from the start.
        a.session = Some(restored);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().completed(), 4);
    }
    #[test]
    fn a_crash_between_staging_and_checkpoint_converts_the_image_again() {
        let root = tempfile::tempdir().unwrap();
        let mut s = planned_many(root.path(), 3, 64, Parallel::Fixed(3));
        workspace::create(&s).unwrap();
        let path = root.path().join("session.json");
        // Job 0 was recorded Running, job 1 not even that; both staged a file before the
        // crash. A half-written staging file is as stale as a complete one.
        s.jobs[0].state = JobState::Running;
        s.state = BatchState::Running;
        session::save(&s, &path).unwrap();
        fs::write(&s.jobs[0].staging, b"converted before the crash").unwrap();
        fs::write(&s.jobs[1].staging, b"half").unwrap();
        let restored = session::load(&path).unwrap();
        assert_eq!(restored.state, BatchState::Paused);
        assert!(restored.jobs.iter().all(|j| j.state == JobState::Pending));
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        a.session = Some(restored);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!(
            (s.state, s.completed(), s.failed()),
            (BatchState::Finished, 3, 0)
        );
        // Converted again, not the stale bytes (create_new would have refused them).
        for job in &s.jobs {
            assert_eq!(image::image_dimensions(&job.output).unwrap(), (64, 64));
        }
    }
    #[test]
    fn a_crash_after_publishing_before_the_checkpoint_finishes_on_restore() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        a.save_interval = Duration::from_secs(3600);
        a.finalize_slice = Duration::ZERO; // One file per tick.
        let mut s = planned_many(root.path(), 3, 64, Parallel::Fixed(3));
        workspace::create(&s).unwrap();
        for job in &mut s.jobs {
            fs::write(&job.staging, b"converted").unwrap();
            job.state = JobState::Staged;
        }
        s.state = BatchState::Finalizing;
        a.session = Some(s);
        a.save().unwrap();
        a.tick().unwrap();
        let s = a.session.as_ref().unwrap();
        assert_eq!(s.completed(), 1);
        let first = s.jobs[0].clone();
        // Published, but the throttle holds back its checkpoint, so its staging hard link
        // stays: a crash now finds the output linked to it.
        assert!(first.output.is_file() && first.staging.is_file());
        let restored = session::load(&a.checkpoint).unwrap();
        assert!(restored.jobs.iter().all(|j| j.state == JobState::Staged));
        // Without a crash the link goes with the next write.
        a.save().unwrap();
        assert!(first.output.is_file() && !first.staging.exists());
        assert_eq!(
            session::load(&a.checkpoint).unwrap().jobs[0].state,
            JobState::Completed
        );
        // The crash instead: the checkpoint from before that write, and the files as they
        // were then (the staging file still linked to the published output).
        let root2 = tempfile::tempdir().unwrap();
        let (mut b, _events) = media_actor(root2.path(), &FakeMedia::default());
        let mut restored = restored;
        fs::hard_link(&first.output, &restored.jobs[0].staging).unwrap();
        restored.state = BatchState::Paused;
        b.session = Some(restored);
        b.command(Command::Resume).unwrap();
        settle(&mut b);
        let s = b.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 3));
        assert!(
            s.jobs
                .iter()
                .all(|j| fs::read(&j.output).unwrap() == b"converted")
        );
        assert!(!workspace::root(&s.config.output, s.id, s.version).exists());
    }
    #[test]
    fn checkpoints_are_throttled_during_progress_but_transitions_are_written() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        a.save_interval = Duration::from_secs(3600);
        a.snapshot_interval = Duration::from_secs(3600);
        a.session = Some(planned_many(root.path(), 12, 32, Parallel::Fixed(4)));
        a.command(Command::Resume).unwrap();
        let resumed = session::load(&a.checkpoint).unwrap();
        assert_eq!(resumed.state, BatchState::Paused); // Load turns Running into Paused.
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 12));
        // Resume, Finalizing, Finished and the completion marker: four writes for 12
        // starts, 12 conversions and 12 publications.
        let saved = records(root.path(), "checkpoint_saved");
        let states: Vec<_> = saved.iter().map(|r| r["data"]["state"].clone()).collect();
        assert_eq!(states, ["Running", "Finalizing", "Finished", "Finished"]);
        assert!(
            saved
                .iter()
                .all(|r| r["data"]["save_ms"].as_f64().is_some())
        );
        let stats = &records(root.path(), "checkpoint_stats")[0]["data"];
        assert_eq!(stats["saves"], 4);
        assert!(stats["coalesced"].as_u64().unwrap() >= 24, "{stats}");
        assert_eq!(stats["peak_in_flight"], 4);
        let finished = session::load(&a.checkpoint).unwrap();
        assert_eq!(finished.completed(), 12);
        // Snapshots: the command and the transitions, not one per job.
        let seen = snapshots(&events);
        assert!(seen.len() <= 6, "{}", seen.len());
        assert_eq!(seen.last().unwrap().state, BatchState::Finished);
        // With a short interval progress is written too, at most once per interval.
        let root = tempfile::tempdir().unwrap();
        let (mut b, _events) = media_actor(root.path(), &FakeMedia::default());
        b.save_interval = Duration::from_millis(1);
        b.session = Some(planned_many(root.path(), 6, 32, Parallel::Fixed(2)));
        b.command(Command::Resume).unwrap();
        settle(&mut b);
        assert!(records(root.path(), "checkpoint_saved").len() > 4);
    }
    #[test]
    fn copies_run_in_parallel_and_wake_the_engine_when_they_end() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = planned_copy(root.path());
        s.config.parallel = Parallel::Fixed(3);
        let (wake, woken) = mpsc::channel();
        a.wake = Some(std::sync::Arc::new(move || {
            let _ = wake.send(());
        }));
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        assert_eq!(a.active.len(), 3);
        for _ in 0..3 {
            woken.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        // Woken means done: one tick collects all three.
        assert!(a.active.iter_mut().all(|(_, c)| c.done().unwrap()));
        a.tick().unwrap();
        assert!(a.active.is_empty());
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 3));
    }

    // ---- Command latency under load, Parallel images changed mid-run ----

    #[test]
    fn many_workers_queue_one_wake_until_the_loop_collects() {
        let (send, receive) = mpsc::channel();
        let woken = Arc::new(AtomicBool::new(false));
        let wake = coalesced_wake(Commands(send), woken.clone());
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let wake = wake.clone();
                thread::spawn(move || {
                    for _ in 0..1000 {
                        wake();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        // 8000 jobs ended: one Wake.
        assert_eq!(receive.try_iter().count(), 1);
        // The loop collects; the next ending queues the next one.
        woken.swap(false, Ordering::AcqRel);
        wake();
        wake();
        assert_eq!(receive.try_iter().count(), 1);
    }

    /// The engine loop on its own thread, as `Engine` runs it, with a command queue the test
    /// holds, the coalesced wake-up and the threaded prober. Checkpoints and snapshots are
    /// throttled as in the app.
    fn running_engine(
        root: &std::path::Path,
        estimator: fn(&Job) -> u64,
    ) -> (Commands, Wake, Receiver<Event>, thread::JoinHandle<()>) {
        let (mut a, events) = actor_with(root, FakePower::default());
        let (send, receive) = mpsc::channel();
        let commands = Commands(send);
        let woken = Arc::new(AtomicBool::new(false));
        let wake = coalesced_wake(commands.clone(), woken.clone());
        a.receive = receive;
        a.woken = woken;
        a.wake = Some(wake.clone());
        a.prober = Prober::spawn_with(Some(wake.clone()), estimator);
        a.save_interval = SAVE_INTERVAL;
        a.snapshot_interval = SNAPSHOT_INTERVAL;
        a.media = Box::new(FakeMedia::default());
        (commands, wake, events, thread::spawn(move || a.run()))
    }
    /// Send `command` and wait for the engine to answer it (`Event::Handled`). Returns how
    /// long that took and the last snapshot before the answer.
    fn answered(
        commands: &Commands,
        events: &Receiver<Event>,
        command: Command,
    ) -> (Duration, Option<Session>) {
        let sent = std::time::Instant::now();
        commands.send(command).unwrap();
        let mut last = None;
        loop {
            match events.recv_timeout(Duration::from_secs(10)).unwrap() {
                Event::Snapshot(s) => last = Some(*s),
                Event::Handled(_) => return (sent.elapsed(), last),
                Event::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    }
    /// Wait for a snapshot whose state is `state`.
    fn until_state(events: &Receiver<Event>, state: BatchState) -> Session {
        loop {
            match events.recv_timeout(Duration::from_secs(20)).unwrap() {
                Event::Snapshot(s) if s.state == state => return *s,
                Event::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    }
    /// Log records in sequence order.
    fn log(root: &std::path::Path) -> Vec<serde_json::Value> {
        let mut all: Vec<serde_json::Value> = fs::read_dir(root.join("logs"))
            .unwrap()
            .flat_map(|f| {
                fs::read_to_string(f.unwrap().path())
                    .unwrap()
                    .lines()
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect();
        all.sort_by_key(|r| r["sequence"].as_u64());
        all
    }
    /// Budget for the engine's own share of a command's latency (its wait in the queue plus
    /// its handling), in ms: 100 ms, what the latency guarantee in
    /// `docs/rust-engine.md#engine-loop-and-command-latency` promises on a desktop, and 500 ms
    /// when `CI` is set (GitHub Actions sets `CI=true`). A shared 2-vCPU runner schedules the
    /// flooded test's 30+ threads on two processors, so the engine thread can wait there for a
    /// time slice longer than its work takes (101 ms and 127 ms seen on GitHub Actions for
    /// commands that take 9–11 ms on a desktop).
    fn engine_share_budget_ms() -> f64 {
        if std::env::var_os("CI").is_some() {
            500.0
        } else {
            100.0
        }
    }
    #[test]
    fn pause_and_force_stop_answer_at_once_while_workers_flood_the_engine() {
        let root = tempfile::tempdir().unwrap();
        // Many tiny images, 16 at a time: jobs end and start all the time. Each header read
        // takes 30 ms, as on a hard disk busy with the images in flight (150 ms measured).
        let planned = planned_many(root.path(), 400, 8, Parallel::Fixed(16));
        fn busy_disk(job: &Job) -> u64 {
            thread::sleep(Duration::from_millis(30));
            estimate(job)
        }
        let (commands, wake, events, engine) = running_engine(root.path(), busy_disk);
        // Fake workers on top: 16 threads that each report an ending job every 20 µs, as
        // hundreds of thousands of short jobs a second would.
        let flooding = Arc::new(AtomicBool::new(true));
        let floods: Vec<_> = (0..16)
            .map(|_| {
                let (wake, flooding) = (wake.clone(), flooding.clone());
                thread::spawn(move || {
                    while flooding.load(Ordering::Relaxed) {
                        wake();
                        thread::sleep(Duration::from_micros(20));
                    }
                })
            })
            .collect();
        answered(&commands, &events, Command::Start(planned));
        answered(&commands, &events, Command::Resume);
        thread::sleep(Duration::from_millis(300));
        let (took, shown) = answered(&commands, &events, Command::Pause);
        // End to end, with the test's own threads on the same processors; the engine's own
        // share is checked against `engine_share_budget_ms` from the log below.
        assert!(took < Duration::from_secs(1), "Pause took {took:?}");
        let shown = shown.unwrap();
        assert!(
            matches!(shown.state, BatchState::Pausing | BatchState::Paused),
            "{:?}",
            shown.state
        );
        let paused = if shown.state == BatchState::Paused {
            shown
        } else {
            until_state(&events, BatchState::Paused)
        };
        assert!(paused.jobs.iter().all(|j| j.state != JobState::Running));
        // Some converted, many still pending: the pause stopped the batch midway.
        let pending = paused
            .jobs
            .iter()
            .filter(|j| j.state == JobState::Pending)
            .count();
        assert!(pending > 0 && pending < 400, "{pending}");
        // No job started once the Pause was applied.
        let records = log(root.path());
        let applied = records
            .iter()
            .position(|r| r["event"] == "command_applied" && r["data"]["command"] == "pause")
            .unwrap();
        assert!(
            records[applied..]
                .iter()
                .all(|r| r["event"] != "job_started"),
            "a job started after the Pause"
        );
        // Force stop in the middle of the resumed run, still flooded.
        answered(&commands, &events, Command::Resume);
        thread::sleep(Duration::from_millis(200));
        let (took, shown) = answered(&commands, &events, Command::StopAndRequeue);
        assert!(took < Duration::from_secs(1), "Force stop took {took:?}");
        let stopped = shown.unwrap();
        assert_eq!(stopped.state, BatchState::Paused);
        assert!(stopped.jobs.iter().all(|j| j.state != JobState::Running));
        flooding.store(false, Ordering::Relaxed);
        for flood in floods {
            flood.join().unwrap();
        }
        commands.send(Command::Shutdown).unwrap();
        engine.join().unwrap();
        // Each command was applied within 100 ms of being sent (500 ms on CI, see
        // `engine_share_budget_ms`): its wait in the queue plus its handling (the Pause
        // writes a checkpoint, Force stop waits for 16 workers).
        let budget = engine_share_budget_ms();
        let records = log(root.path());
        for (at, r) in records.iter().enumerate() {
            // Shutdown ends the engine without a `command_applied`.
            if r["event"] != "command_received" || r["data"]["command"] == "shutdown" {
                continue;
            }
            let queued = r["data"]["queued_ms"].as_f64().unwrap();
            let applied = records[at..]
                .iter()
                .find(|a| a["event"] == "command_applied")
                .unwrap();
            let handling =
                applied["elapsed_ms"].as_f64().unwrap() - r["elapsed_ms"].as_f64().unwrap();
            let command = &r["data"]["command"];
            eprintln!("{command}: queued {queued} ms, applied after {handling} ms more");
            if command != "restore" {
                assert!(
                    queued + handling < budget,
                    "{command}: {queued} + {handling} ms (budget {budget} ms)"
                );
            }
        }
        let stats: Vec<_> = records
            .iter()
            .filter(|r| r["event"] == "loop_stats")
            .collect();
        assert!(!stats.is_empty());
        assert!(stats[0]["data"]["wakes"].as_u64().unwrap() > 0);
        assert!(stats[0]["data"]["probes"].as_u64().unwrap() > 0);
    }
    #[test]
    fn a_dispatch_stops_for_a_command_that_arrives_meanwhile() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let (send, receive) = mpsc::channel();
        a.receive = receive;
        a.session = Some(planned_many(root.path(), 6, 32, Parallel::Fixed(4)));
        a.command(Command::Resume).unwrap();
        // A Pause sent before the tick: dispatch takes it into the inbox and starts nothing.
        Commands(send).send(Command::Pause).unwrap();
        a.tick().unwrap();
        assert!(a.active.is_empty());
        assert!(a.again && a.inbox.len() == 1);
        let Envelope { command, .. } = a.inbox.pop_front().unwrap();
        a.command(command).unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);
        a.tick().unwrap();
        assert!(a.active.is_empty());
        assert!(records(root.path(), "job_started").is_empty());
    }
    #[test]
    fn dispatch_waits_for_the_prober_and_is_woken_by_it() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let (send, receive) = mpsc::channel();
        a.receive = receive;
        let woken = Arc::new(AtomicBool::new(false));
        let wake = coalesced_wake(Commands(send), woken.clone());
        a.woken = woken;
        a.wake = Some(wake.clone());
        a.prober = Prober::spawn(Some(wake));
        a.session = Some(planned_many(root.path(), 4, 32, Parallel::Fixed(4)));
        a.command(Command::Resume).unwrap();
        // The headers are read on the prober's threads, which wake the loop; nothing on
        // this thread waits for them.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while a.active.len() < 4 {
            assert!(std::time::Instant::now() < deadline);
            if let Ok(Envelope { command, .. }) = a.receive.recv_timeout(Duration::from_secs(1)) {
                assert!(matches!(command, Command::Wake));
            }
            a.tick().unwrap();
        }
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().completed(), 4);
        let started = records(root.path(), "job_started");
        assert!(
            started
                .iter()
                .all(|r| r["data"]["estimate_mb"].as_u64() == Some(16))
        );
    }
    #[test]
    fn force_stop_keeps_an_image_found_already_published() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let mut s = planned_many(root.path(), 1, 32, Parallel::Fixed(2));
        workspace::create(&s).unwrap();
        // A crash after publishing, before the checkpoint said Completed: the restored job
        // is Pending and its output is the staging file.
        fs::write(&s.jobs[0].staging, b"converted").unwrap();
        fs::create_dir_all(s.jobs[0].output.parent().unwrap()).unwrap();
        fs::hard_link(&s.jobs[0].staging, &s.jobs[0].output).unwrap();
        s.state = BatchState::Paused;
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        // Its worker finds the output published; Force stop comes before the collect.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !a.active[0].1.done().unwrap() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        a.command(Command::StopAndRequeue).unwrap();
        let job = job(&a).clone();
        assert_eq!(job.state, JobState::Staged);
        assert!(
            job.staging.is_file() && same_file::is_same_file(&job.staging, &job.output).unwrap()
        );
        assert_eq!(records(root.path(), "published_kept").len(), 1);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 1));
        assert_eq!(fs::read(&s.jobs[0].output).unwrap(), b"converted");
    }
    #[test]
    fn parallel_images_change_mid_run_for_the_next_dispatch_and_survive_a_restore() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        a.session = Some(planned_many(root.path(), 12, 120, Parallel::Fixed(2)));
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        assert_eq!(a.active.len(), 2);
        // Raised: the next dispatch starts up to four.
        a.command(Command::SetParallel(Parallel::Fixed(4))).unwrap();
        assert_eq!(a.limit(), 4);
        a.tick().unwrap();
        assert_eq!(a.active.len(), 4);
        // Lowered: nothing in flight is stopped, and no job starts until fewer than one run.
        a.command(Command::SetParallel(Parallel::Fixed(1))).unwrap();
        assert_eq!(a.active.len(), 4);
        let in_flight_before = records(root.path(), "job_started").len();
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.completed()), (BatchState::Finished, 12));
        let started = records(root.path(), "job_started");
        assert!(
            started[in_flight_before..]
                .iter()
                .all(|r| r["data"]["in_flight"] == 1)
        );
        // Each change is logged, and during the run the new limit is sent and logged.
        let changes = records(root.path(), "parallel_setting_changed");
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0]["data"]["from"], json!({"Fixed": 2}));
        assert_eq!(changes[1]["data"]["to"], json!({"Fixed": 1}));
        let limits: Vec<_> = records(root.path(), "parallel_limit_changed")
            .iter()
            .map(|r| (r["data"]["reason"].clone(), r["data"]["to"].clone()))
            .collect();
        assert_eq!(
            limits,
            [
                (json!("fixed"), json!(2)),
                (json!("setting"), json!(4)),
                (json!("setting"), json!(1))
            ]
        );
        let sent: Vec<_> = events
            .try_iter()
            .filter_map(|e| match e {
                Event::Parallel { limit, auto } => Some((limit, auto)),
                _ => None,
            })
            .collect();
        assert_eq!(sent, [(2, false), (4, false), (1, false)]);
        // Saved at once: a restore has the new setting.
        assert_eq!(
            session::load(&a.checkpoint).unwrap().config.parallel,
            Parallel::Fixed(1)
        );
    }
    #[test]
    fn switching_to_auto_mid_run_takes_the_limit_from_the_load_and_a_paused_queue_keeps_it() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, events) = media_actor(root.path(), &FakeMedia::default());
        let sampler = FakeSampler::default();
        a.sampler = Box::new(sampler.clone());
        a.session = Some(planned_many(root.path(), 8, 120, Parallel::Fixed(1)));
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        assert_eq!(a.active.len(), 1);
        // Other programs keep 9 of 12 processors busy: Auto allows three.
        a.load = Some(parallel::Load {
            system: 9.0 / 12.0,
            own: 0.0,
            available_memory: 16 << 30,
            total_memory: 32 << 30,
        });
        a.command(Command::SetParallel(Parallel::Auto)).unwrap();
        assert_eq!(a.limit(), 3);
        a.tick().unwrap();
        assert_eq!(a.active.len(), 3);
        let change = records(root.path(), "parallel_limit_changed")
            .pop()
            .unwrap();
        assert_eq!(
            (
                &change["data"]["mode"],
                &change["data"]["reason"],
                &change["data"]["to"]
            ),
            (&json!("Auto"), &json!("setting"), &json!(3))
        );
        assert!(events.try_iter().any(|e| matches!(
            e,
            Event::Parallel {
                limit: 3,
                auto: true
            }
        )));
        // Paused, then changed back: stored only, and the next run starts with it.
        a.command(Command::Pause).unwrap();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);
        a.command(Command::SetParallel(Parallel::Fixed(2))).unwrap();
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.config.parallel, Parallel::Fixed(2));
        let root2 = tempfile::tempdir().unwrap();
        let (mut b, _events) = media_actor(root2.path(), &FakeMedia::default());
        b.session = Some(restored);
        b.command(Command::Resume).unwrap();
        b.tick().unwrap();
        assert_eq!(b.active.len(), 2);
        let first = &records(root2.path(), "parallel_limit_changed")[0]["data"];
        assert_eq!(
            (&first["reason"], &first["to"]),
            (&json!("fixed"), &json!(2))
        );
        settle(&mut b);
        // Out of range is clamped; without a queue the setting waits for the next scan.
        b.command(Command::SetParallel(Parallel::Fixed(0))).unwrap();
        assert_eq!(
            b.session.as_ref().unwrap().config.parallel,
            Parallel::Fixed(1)
        );
        b.session = None;
        assert!(b.command(Command::SetParallel(Parallel::Auto)).is_err());
    }

    /// Scan Input (`archive_config` files) and return the archive sets found, by file name.
    fn scanned_archives(
        a: &mut Actor,
        events: &Receiver<Event>,
        root: &std::path::Path,
    ) -> HashMap<String, PathBuf> {
        a.command(Command::ScanInput(root.join("in"))).unwrap();
        let inventory = events
            .try_iter()
            .find_map(|e| match e {
                Event::InputScanned { inventory, .. } => Some(inventory),
                _ => None,
            })
            .unwrap();
        inventory
            .archives
            .iter()
            .map(|f| (filename(&f.path), f.path.clone()))
            .collect()
    }
    fn list(root: &std::path::Path, archives: &[&PathBuf]) -> Command {
        Command::ListArchives {
            archives: archives.iter().map(|p| (*p).clone()).collect(),
            sevenzip: "7z".into(),
            vault: root.join("vault.json"),
        }
    }
    /// The `ArchiveListed` events by archive file name, and the progress sent meanwhile.
    type Listed = Vec<(String, std::result::Result<Arc<ArchiveContents>, Failure>)>;
    fn listing_events(events: &Receiver<Event>) -> (Listed, Vec<(String, usize, usize, usize)>) {
        let (mut listed, mut progress) = (Vec::new(), Vec::new());
        for event in events.try_iter() {
            match event {
                Event::ArchiveListed { archive, result } => {
                    listed.push((filename(&archive), result))
                }
                Event::ArchiveListing {
                    archive,
                    attempt,
                    total,
                    queued,
                } => progress.push((filename(&archive), attempt, total, queued)),
                _ => {}
            }
        }
        (listed, progress)
    }
    fn list_calls(fake: &FakeArchiver, name: &str) -> usize {
        fake.calls()
            .iter()
            .filter(|c| c.starts_with(&format!("list {name}")))
            .count()
    }
    const ALBUM_LISTING: &str = "Path = album.zip\nType = zip\n\n----------\nPath = Album\nFolder = +\nSize = 0\n\nPath = Album\\a.jpg\nFolder = -\nSize = 100\n\nPath = Album\\b.PNG\nFolder = -\nSize = 200\n\nPath = Album\\clip.mp4\nFolder = -\nSize = 1000\n\nPath = notes.txt\nFolder = -\nSize = 5\n\n";

    #[test]
    fn expanding_an_archive_lists_it_counts_its_media_and_answers_again_from_the_cache() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.listing("album.zip", 0, ALBUM_LISTING, "");
        let (mut a, events) = archive_actor(root.path(), &fake);
        archive_config(root.path(), &["album.zip", "photo.jpg"]);
        let found = scanned_archives(&mut a, &events, root.path());
        let album = &found["album.zip"];
        // Scanning lists nothing by itself.
        assert_eq!(list_calls(&fake, "album.zip"), 0);
        a.command(list(root.path(), &[album])).unwrap();
        settle(&mut a);
        let (listed, progress) = listing_events(&events);
        assert_eq!(progress, [("album.zip".to_owned(), 1, 1, 0)]);
        let [(name, Ok(contents))] = &listed[..] else {
            panic!("{listed:?}");
        };
        assert_eq!(name, "album.zip");
        assert_eq!(
            (
                contents.entries.len(),
                contents.files,
                contents.images,
                contents.videos,
                contents.bytes,
                contents.unpacked
            ),
            (5, 4, 2, 1, 1300, 1305)
        );
        assert!(contents.entries[0].is_dir);
        assert_eq!(contents.entries[2].path, "Album\\b.PNG");
        let record = &records(root.path(), "archive_listed")[0];
        assert_eq!(record["level"], "INFO");
        let d = &record["data"];
        assert_eq!(
            (
                &d["attempt"],
                &d["attempts"],
                &d["entries"],
                &d["files"],
                &d["bytes"],
                &d["class"],
                &d["headers_encrypted"]
            ),
            (
                &json!(1),
                &json!(1),
                &json!(5),
                &json!(4),
                &json!(1305),
                &serde_json::Value::Null,
                &json!(false)
            )
        );
        // Opened again: from the cache, without 7-Zip and without a second record.
        a.command(list(root.path(), &[album])).unwrap();
        settle(&mut a);
        let (listed, progress) = listing_events(&events);
        assert!(progress.is_empty());
        assert!(matches!(&listed[..], [(_, Ok(again))] if Arc::ptr_eq(again, contents)));
        assert_eq!(list_calls(&fake, "album.zip"), 1);
        assert_eq!(records(root.path(), "archive_listed").len(), 1);
    }

    #[test]
    fn encrypted_headers_are_listed_with_a_vault_password_that_extraction_then_tries_first() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("headers.7z", "pw-right", true);
        write_vault(root.path(), &["pw-wrong", "pw-right"]);
        let (mut a, events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["headers.7z"]);
        let found = scanned_archives(&mut a, &events, root.path());
        a.command(list(root.path(), &[&found["headers.7z"]]))
            .unwrap();
        settle(&mut a);
        let (listed, _) = listing_events(&events);
        let [(_, Ok(contents))] = &listed[..] else {
            panic!("{listed:?}");
        };
        assert!(contents.entries[0].encrypted);
        assert_eq!(
            fake.calls(),
            [
                "list headers.7z",
                "list headers.7z with pw-wrong",
                "list headers.7z with pw-right"
            ]
        );
        let d = &records(root.path(), "archive_listed")[0]["data"];
        assert_eq!(
            (
                &d["attempt"],
                &d["attempts"],
                &d["headers_encrypted"],
                &d["remembered"]
            ),
            (&json!(3), &json!(3), &json!(true), &json!(true))
        );
        // Extraction starts with the password that listed it: no attempt is repeated.
        let archived = root.path().join("archived-originals");
        a.command(Command::ExtractArchives {
            config,
            setup: ArchiveSetup {
                archived_originals: archived,
                start_after_extract: false,
            },
        })
        .unwrap();
        run_until_settled(&mut a);
        let calls: Vec<_> = fake
            .calls()
            .into_iter()
            .filter(|c| !c.starts_with("check"))
            .collect();
        assert_eq!(
            calls[3..],
            [
                "list headers.7z with pw-right",
                "extract headers.7z with pw-right"
            ]
        );
        let finished = &records(root.path(), "archive_extraction_finished")[0]["data"];
        assert_eq!(
            (&finished["attempt"], &finished["attempts"]),
            (&json!(1), &json!(3))
        );
        assert!(!written(&a, root.path()).contains("pw-"));
    }

    #[test]
    fn without_the_password_an_encrypted_archive_fails_as_password_required() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.encrypt("headers.rar", "pw-right", true);
        write_vault(root.path(), &["pw-one"]);
        let (mut a, events) = archive_actor(root.path(), &fake);
        archive_config(root.path(), &["headers.rar"]);
        let found = scanned_archives(&mut a, &events, root.path());
        a.command(list(root.path(), &[&found["headers.rar"]]))
            .unwrap();
        settle(&mut a);
        let (listed, _) = listing_events(&events);
        let [(_, Err(failure))] = &listed[..] else {
            panic!("{listed:?}");
        };
        assert_eq!(failure.class, ArchiveFailure::PasswordRequired);
        assert!(
            failure
                .message
                .contains("the one vault password did not work")
        );
        let record = &records(root.path(), "archive_listed")[0];
        assert_eq!(record["level"], "WARN");
        assert_eq!(record["data"]["class"], json!("PasswordRequired"));
        assert_eq!(record["data"]["attempt"], json!(2));
        // Not cached: once the password is in the vault, opening the row again lists it.
        write_vault(root.path(), &["pw-one", "pw-right"]);
        a.command(list(root.path(), &[&found["headers.rar"]]))
            .unwrap();
        settle(&mut a);
        let (listed, _) = listing_events(&events);
        assert!(matches!(&listed[..], [(_, Ok(_))]), "{listed:?}");
        let logged: String = records(root.path(), "archive_listed")
            .iter()
            .map(|r| r.to_string())
            .collect();
        assert!(!logged.contains("pw-"), "{logged}");
    }

    #[test]
    fn list_all_runs_one_archive_at_a_time_and_stop_leaves_the_rest_unlisted() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        let (mut a, events) = archive_actor(root.path(), &fake);
        archive_config(root.path(), &["a.zip", "b.zip", "c.zip"]);
        let found = scanned_archives(&mut a, &events, root.path());
        let all = [&found["a.zip"], &found["b.zip"], &found["c.zip"]];
        a.command(list(root.path(), &all)).unwrap();
        settle(&mut a);
        let (listed, progress) = listing_events(&events);
        let names: Vec<_> = listed
            .iter()
            .map(|(n, r)| (n.as_str(), r.is_ok()))
            .collect();
        assert_eq!(names, [("a.zip", true), ("b.zip", true), ("c.zip", true)]);
        let shown: Vec<_> = progress.iter().map(|p| (p.0.as_str(), p.3)).collect();
        assert_eq!(shown, [("a.zip", 2), ("b.zip", 1), ("c.zip", 0)]);

        // Again after a change, with the first one hanging in 7-Zip: the others wait.
        for name in ["a.zip", "b.zip", "c.zip"] {
            fs::write(root.path().join("in").join(name), b"changed since").unwrap();
        }
        let found = scanned_archives(&mut a, &events, root.path());
        fake.hang.lock().unwrap().insert("a.zip".into());
        let all = [&found["a.zip"], &found["b.zip"], &found["c.zip"]];
        a.command(list(root.path(), &all)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while list_calls(&fake, "a.zip") < 2 {
            assert!(Instant::now() < deadline, "the listing did not start");
            thread::sleep(Duration::from_millis(5));
        }
        a.tick().unwrap();
        assert!(a.listing.busy());
        assert_eq!(a.listing.queue.len(), 2);
        // The same archives again are not queued twice.
        a.command(list(root.path(), &all)).unwrap();
        assert_eq!(a.listing.queue.len(), 2);
        a.command(Command::StopListing).unwrap();
        assert!(!a.listing.busy());
        let (listed, _) = listing_events(&events);
        let stopped: Vec<_> = listed
            .iter()
            .map(|(n, r)| (n.as_str(), r.as_ref().err().map(|f| f.class)))
            .collect();
        assert_eq!(
            stopped,
            [
                ("a.zip", Some(ArchiveFailure::Stopped)),
                ("b.zip", Some(ArchiveFailure::Stopped)),
                ("c.zip", Some(ArchiveFailure::Stopped)),
            ]
        );
        assert_eq!(
            (list_calls(&fake, "b.zip"), list_calls(&fake, "c.zip")),
            (1, 1)
        );
        let last = records(root.path(), "archive_listed").pop().unwrap();
        assert_eq!(last["data"]["class"], json!("Stopped"));
        assert_eq!(last["level"], "INFO");
    }

    #[test]
    fn a_scan_or_a_queue_stops_the_listing_and_an_open_queue_refuses_one() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        fake.hang.lock().unwrap().insert("a.zip".into());
        let (mut a, events) = archive_actor(root.path(), &fake);
        archive_config(root.path(), &["a.zip", "b.zip"]);
        let found = scanned_archives(&mut a, &events, root.path());
        a.command(list(root.path(), &[&found["a.zip"], &found["b.zip"]]))
            .unwrap();
        // A new scan kills the listing and drops the archive waiting.
        a.command(Command::ScanInput(root.path().join("in")))
            .unwrap();
        assert!(!a.listing.busy());
        let (listed, _) = listing_events(&events);
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().all(|(_, r)| {
            r.as_ref()
                .is_err_and(|f| f.class == ArchiveFailure::Stopped)
        }));
        // A Ready queue refuses a listing, which runs nothing.
        fs::create_dir(root.path().join("queue")).unwrap();
        a.session = Some(planned(&root.path().join("queue")));
        assert_eq!(session(&a).state, BatchState::Ready);
        a.command(list(root.path(), &[&found["b.zip"]])).unwrap();
        let events: Vec<_> = events.try_iter().collect();
        assert!(events.iter().any(|e| matches!(
            e,
            Event::Error(text) if text.contains("Close the current queue before listing archives")
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            Event::ArchiveListed { result: Err(f), .. } if f.class == ArchiveFailure::Stopped
        )));
        assert!(!a.listing.busy());
        assert_eq!(list_calls(&fake, "b.zip"), 0);
    }

    #[test]
    fn a_rescan_keeps_the_cached_result_of_an_unchanged_archive_only() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        let (mut a, events) = archive_actor(root.path(), &fake);
        archive_config(root.path(), &["kept.zip", "changed.zip"]);
        let found = scanned_archives(&mut a, &events, root.path());
        a.command(list(
            root.path(),
            &[&found["kept.zip"], &found["changed.zip"]],
        ))
        .unwrap();
        settle(&mut a);
        let _ = listing_events(&events);
        fs::write(root.path().join("in/changed.zip"), b"a longer archive now").unwrap();
        a.command(Command::ScanInput(root.path().join("in")))
            .unwrap();
        let events_after: Vec<_> = events.try_iter().collect();
        // The scan first, then the result that is still valid.
        assert!(matches!(events_after[0], Event::InputScanned { .. }));
        let resent: Vec<_> = events_after
            .iter()
            .filter_map(|e| match e {
                Event::ArchiveListed {
                    archive,
                    result: Ok(_),
                } => Some(filename(archive)),
                _ => None,
            })
            .collect();
        assert_eq!(resent, ["kept.zip"]);
        a.command(list(
            root.path(),
            &[&found["kept.zip"], &found["changed.zip"]],
        ))
        .unwrap();
        settle(&mut a);
        assert_eq!(
            (
                list_calls(&fake, "kept.zip"),
                list_calls(&fake, "changed.zip")
            ),
            (1, 2)
        );
    }

    #[test]
    fn a_compressed_tar_is_reported_as_not_listable_without_running_7zip() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver::default();
        let (mut a, events) = archive_actor(root.path(), &fake);
        archive_config(root.path(), &["photos.tar.gz", "set.part2.rar"]);
        let found = scanned_archives(&mut a, &events, root.path());
        a.command(list(
            root.path(),
            &[&found["photos.tar.gz"], &found["set.part2.rar"]],
        ))
        .unwrap();
        settle(&mut a);
        let (listed, _) = listing_events(&events);
        let failures: Vec<_> = listed
            .iter()
            .map(|(n, r)| {
                let f = r.as_ref().unwrap_err();
                (n.as_str(), f.class, f.message.clone())
            })
            .collect();
        assert_eq!(
            failures,
            [
                (
                    "photos.tar.gz",
                    ArchiveFailure::Other,
                    contents::INNER_TAR.to_owned()
                ),
                (
                    "set.part2.rar",
                    ArchiveFailure::Corrupt,
                    "The first volume set.part1.rar of this multi-volume archive is missing."
                        .to_owned()
                ),
            ]
        );
        assert!(fake.calls().iter().all(|c| !c.starts_with("list")));
    }
}
