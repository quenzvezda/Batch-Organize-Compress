use crate::{
    archive::{self, Archiver, Failure},
    diagnostics::Log,
    metadata::{self, Media},
    model::*,
    paths, planner,
    power::{self, Abort, PendingShutdown, Power},
    session, sound, vault,
    worker::Conversion,
    workspace,
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant, SystemTime},
};

pub enum Command {
    Plan(Config),
    ConfirmPlan {
        request_id: uuid::Uuid,
        accepted: bool,
    },
    Start(Session),
    TestSound(SoundSettings),
    Pause,
    Resume,
    StopAndRequeue,
    RetryFailed,
    CloseQueue,
    /// Change the loaded batch's shutdown setting. Allowed in every state; it only affects
    /// a finish that has not happened yet and never reschedules a pending shutdown.
    SetShutdown(ShutdownSettings),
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
}
impl Command {
    fn name(&self) -> &'static str {
        match self {
            Self::Plan(_) => "plan",
            Self::ConfirmPlan { .. } => "confirm_plan",
            Self::Start(_) => "restore",
            Self::TestSound(_) => "test_sound",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::StopAndRequeue => "stop_requeue",
            Self::RetryFailed => "retry_failed",
            Self::CloseQueue => "close_queue",
            Self::SetShutdown(_) => "set_shutdown",
            Self::CancelShutdown => "cancel_shutdown",
            Self::Shutdown => "shutdown",
            Self::Log { .. } => "log",
        }
    }
}
pub enum Event {
    ConfirmationRequired {
        request_id: uuid::Uuid,
        title: String,
        message: String,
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
    Error(String),
    Closed,
}

pub struct Engine {
    pub commands: Sender<Command>,
    pub events: Receiver<Event>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Engine {
    pub fn spawn(checkpoint: PathBuf) -> Self {
        Self::with_power(checkpoint, Box::new(crate::power::System))
    }
    /// Spawn with an injected shutdown backend; tests pass a recorder instead of the real command.
    pub fn with_power(checkpoint: PathBuf, power: Box<dyn Power>) -> Self {
        Self::with_backends(checkpoint, power, Box::new(metadata::Ffmpeg))
    }
    /// Spawn with injected shutdown and ffprobe/ffmpeg backends.
    pub fn with_backends(
        checkpoint: PathBuf,
        power: Box<dyn Power>,
        media: Box<dyn Media>,
    ) -> Self {
        Self::with_archiver(checkpoint, power, media, Box::new(archive::SevenZip))
    }
    /// Spawn with injected shutdown, ffprobe/ffmpeg and 7-Zip backends.
    pub fn with_archiver(
        checkpoint: PathBuf,
        power: Box<dyn Power>,
        media: Box<dyn Media>,
        archiver: Box<dyn Archiver>,
    ) -> Self {
        let (commands, receive) = mpsc::channel();
        let (send, events) = mpsc::channel();
        let thread = thread::spawn(move || {
            Actor {
                checkpoint,
                receive,
                send,
                session: None,
                active: None,
                progress: None,
                log: None,
                pending_plan: None,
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

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Actor {
    checkpoint: PathBuf,
    receive: Receiver<Command>,
    send: Sender<Event>,
    session: Option<Session>,
    active: Option<(usize, Conversion)>,
    /// Last progress sent for the active conversion, to send only changes.
    progress: Option<VideoProgress>,
    log: Option<Log>,
    pending_plan: Option<(uuid::Uuid, Config, paths::Review)>,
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
    fn request_plan(&mut self, config: Config, approved: Option<paths::Review>) -> Result<()> {
        ensure!(
            self.active.is_none()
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
        let review = paths::inspect(&config)?;
        if let Some((title, message)) = review.warning()
            && approved.as_ref() != Some(&review)
        {
            let request_id = uuid::Uuid::new_v4();
            self.record("WARN","path_confirmation_requested",None,json!({"request_id":request_id,"input":review.input,"output":review.output,"missing_output":review.missing_output,"nonempty_output":review.nonempty_output}))?;
            self.pending_plan = Some((request_id, config, review));
            let _ = self.send.send(Event::ConfirmationRequired {
                request_id,
                title: title.into(),
                message,
            });
            return Ok(());
        }
        // Validate all destinations, or the archive folder names, before creation.
        let mut planned = match planner::plan(config) {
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
        if planned.extracting {
            self.check_archiver(&planned)?;
            // Extraction starts at once; the queue is Ready once the files are planned.
            planned.state = BatchState::Running;
        } else if planned.jobs.iter().any(|j| j.kind == Kind::Video) {
            self.check_tools(&planned.config)?;
        }
        review.prepare_output()?;
        if let Some(previous) = &self.session {
            cleanup_workspace(&self.log, previous)?;
        }
        self.session = Some(planned);
        self.save()?;
        self.record_archives()?;
        self.check_vault()?;
        self.record_skipped()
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
    /// 7-Zip is checked only when the scan found archives to extract: it must run, list the
    /// needed formats and extract a tiny test archive, before any folder is created.
    fn check_archiver(&mut self, s: &Session) -> Result<()> {
        let mut formats: Vec<archive::Format> = Vec::new();
        for job in s.archives().filter(|j| j.state == JobState::Pending) {
            if let Some(format) = archive::format_of(&job.input)
                && !formats.contains(&format)
            {
                formats.push(format);
            }
        }
        if formats.is_empty() {
            return Ok(());
        }
        let tool = &s.config.sevenzip;
        let result = self.archiver.check(tool, &formats);
        self.record(
            if result.is_ok() { "INFO" } else { "ERROR" },
            "archive_tool_checked",
            None,
            json!({"path":tool,"formats":formats.iter().map(|f|f.name()).collect::<Vec<_>>(),
                "error":result.as_ref().err().map(|e|format!("{e:#}"))}),
        )?;
        let count = s.archives().count();
        result.with_context(|| {
            format!(
                "7-Zip is needed to extract the {count} archive(s) in the source folder. Install 7-Zip or set its path under Advanced · conversion tools ({}), or turn off Auto-extract",
                tool.display()
            )
        })
    }
    /// Prepare the extraction of a pending archive and launch its first attempt. `Ok(Err(_))`
    /// means the archive failed (it changed, is damaged, no password opens it, it holds links,
    /// does not fit, or 7-Zip cannot start); `Err` is an engine error.
    fn start_archive(&mut self, index: usize) -> Result<std::result::Result<Conversion, Failure>> {
        use crate::model::ArchiveFailure as Class;
        let s = self.session.as_ref().context("Missing session")?;
        let job = &s.jobs[index];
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
        self.extraction = Some(Extraction {
            attempts,
            vault: vault.len(),
            vault_error,
            headers_encrypted: false,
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
        let removed = archive::remove_folder(&job.staging).is_ok();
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
                        self.active = Some((index, process));
                        return self.save();
                    }
                    Err(failure) => self.fail_archive(index, failure, exit, &output)?,
                }
            }
            Err(failure) => self.fail_archive(index, failure, exit, &output)?,
        }
        self.finish_step()
    }
    /// An archive extracted again after the batch started (Retry failed): plan its files on
    /// their own and append them to the queue (`planner::plan_archive`), so they are converted
    /// or copied and published like the rest. When that fails, the archive fails instead and
    /// its folder is removed; no other job changes.
    fn append_archive(&mut self, index: usize) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        let (id, config) = (s.jobs[index].id, s.config.clone());
        let planned = planner::plan_archive(s, id).and_then(|planned| {
            if planned.jobs.iter().any(|j| j.kind == Kind::Video) {
                self.check_tools(&config)?;
            }
            Ok(planned)
        });
        match planned {
            Ok(planned) => {
                let s = self.session.as_mut().context("Missing session")?;
                let (files, folders) = (planned.jobs.len(), planned.folders.len());
                planned.append(s);
                let data = json!({"archive":s.jobs[index].input,"files":files,"folders":folders,
                    "jobs":s.jobs.len(),"state":s.state});
                self.record("INFO", "archive_files_appended", Some(id), data)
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
        let config = s.config.clone();
        let planned = planner::plan_files(s).and_then(|planned| {
            if planned.jobs.iter().any(|j| j.kind == Kind::Video) {
                self.check_tools(&config)?;
            }
            Ok(planned)
        });
        let s = self.session.as_mut().context("Missing session")?;
        match planned {
            Ok(planned) => {
                planned.apply(s);
                s.state = BatchState::Ready;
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
    /// Log the system files a copy-only scan left out: the count and the first paths.
    fn record_skipped(&self) -> Result<()> {
        let Some(s) = self.session.as_ref().filter(|s| !s.skipped.is_empty()) else {
            return Ok(());
        };
        const SHOWN: usize = 50;
        let paths: Vec<_> = s.skipped.iter().take(SHOWN).collect();
        let data = json!({"count":s.skipped.len(),"paths":paths,"truncated":s.skipped.len()>SHOWN,
            "names":SYSTEM_FILES});
        self.record("INFO", "system_files_skipped", None, data)
    }
    /// Every video needs ffprobe, and ffmpeg when its source has a `creation_time`. Checked
    /// at scan time so a missing tool surfaces before hours of encoding, not after.
    fn check_tools(&mut self, config: &Config) -> Result<()> {
        for (tool, name) in [(&config.ffprobe, "ffprobe"), (&config.ffmpeg, "ffmpeg")] {
            let result = self.media.check(tool, name);
            self.record(
                if result.is_ok() { "INFO" } else { "ERROR" },
                "metadata_tool_checked",
                None,
                json!({"tool":name,"path":tool,"error":result.as_ref().err().map(|e|format!("{e:#}"))}),
            )?;
            result.with_context(|| {
                format!(
                    "{name} is needed to keep the recording date of videos. Set its path under Advanced · conversion tools ({})",
                    tool.display()
                )
            })?;
        }
        Ok(())
    }
    /// Read the source `creation_time` before encoding, so the staged encode can get it back.
    fn read_creation_time(&mut self, index: usize) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        let (job, ffprobe) = (&s.jobs[index], &s.config.ffprobe);
        let found = self
            .media
            .probe(ffprobe, &job.input)
            .and_then(|probe| metadata::creation_time(&probe));
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                let message = format!("{error:#}");
                self.record(
                    "ERROR",
                    "metadata_read_failed",
                    Some(job.id),
                    json!({"input":job.input,"ffprobe":ffprobe,"error":message}),
                )?;
                anyhow::bail!(
                    "Cannot read the recording date (creation_time) of the source with ffprobe, so the video was not encoded: {message}"
                );
            }
        };
        self.record(
            "INFO",
            "metadata_read",
            Some(job.id),
            json!({"input":job.input,"creation_time":found.as_ref().map(|f|&f.0),
                "tag":found.as_ref().map(|f|f.1.name())}),
        )?;
        let s = self.session.as_mut().context("Missing session")?;
        s.jobs[index].creation_time = found.map(|(value, _)| value);
        Ok(())
    }
    /// Check the encode kept for a metadata-only run. `Ok(Err(reason))` means it is missing
    /// or unreadable and the job encodes again; `Err` fails the job and keeps the encode.
    fn check_kept_encode(&mut self, index: usize) -> Result<std::result::Result<(), String>> {
        let s = self.session.as_ref().context("Missing session")?;
        let (job, ffprobe) = (&s.jobs[index], &s.config.ffprobe);
        if job.creation_time.is_none() {
            return Ok(Err("the source creation_time was not recorded".into()));
        }
        match fs::metadata(&job.staging) {
            Ok(m) if m.len() > 0 => {}
            Ok(_) => return Ok(Err("the kept encode is empty".into())),
            Err(error) => return Ok(Err(format!("the kept encode is missing: {error}"))),
        }
        let Err(error) = self
            .media
            .probe(ffprobe, &job.staging)
            .and_then(|probe| metadata::creation_time(&probe))
        else {
            return Ok(Ok(()));
        };
        // A broken ffprobe says nothing about the encode, which may have taken hours: keep it.
        self.media
            .check(ffprobe, "ffprobe")
            .context("ffprobe cannot run, so the kept encode could not be checked")?;
        Ok(Err(format!(
            "ffprobe cannot read the kept encode: {error:#}"
        )))
    }
    /// Start copying the staged encode into the second staging file with `creation_time` set.
    fn start_remux(&mut self, index: usize) -> Result<Conversion> {
        let s = self.session.as_ref().context("Missing session")?;
        let (job, ffmpeg) = (&s.jobs[index], &s.config.ffmpeg);
        let creation_time = job
            .creation_time
            .as_deref()
            .context("Missing creation_time for the metadata step")?;
        let target = metadata::remux_path(&job.staging);
        if target.exists() {
            fs::remove_file(&target)?; // A partial remux from a stop or crash.
        }
        // Read now, so a retry follows the preset as it is when the remux runs.
        let faststart = metadata::faststart(&s.config.preset)?;
        let remux = metadata::Remux {
            encoded: &job.staging,
            target: &target,
            creation_time,
            faststart,
        };
        let process = self.media.remux(ffmpeg, &remux)?;
        self.record(
            "INFO",
            "metadata_remux_started",
            Some(job.id),
            json!({"converter_pid":process.id(),"ffmpeg":ffmpeg,"encoded":job.staging,
                "target":target,"creation_time":creation_time,"faststart":faststart}),
        )?;
        Ok(process)
    }
    /// The encode stays in staging, so Retry failed runs only the remux.
    fn fail_remux(&mut self, index: usize, error: &anyhow::Error, output: &str) -> Result<()> {
        let s = self.session.as_mut().context("Missing session")?;
        let job = &mut s.jobs[index];
        let target = metadata::remux_path(&job.staging);
        let removed = !target.exists() || fs::remove_file(&target).is_ok();
        job.state = JobState::Failed(format!(
            "Could not restore the recording date (creation_time): {error:#}. The converted video is kept; Retry failed runs only this step."
        ));
        let data = json!({"error":format!("{error:#}"),"stderr_tail":tail(output),"staging":job.staging,
            "encode_kept":job.staging.is_file(),"partial_removed":removed});
        let job_id = job.id;
        self.record("ERROR", "metadata_remux_failed", Some(job_id), data)
    }
    /// A finished HandBrake run, copy or image conversion. A video whose source has a
    /// `creation_time` moves straight on to the metadata remux, which still counts as the
    /// current file for Pause.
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
            fs::OpenOptions::new()
                .write(true)
                .open(&job.staging)?
                .sync_all()?;
            Ok(())
        });
        let remux = result.is_ok() && job.kind == Kind::Video && job.creation_time.is_some();
        job.state = match result {
            Ok(()) => JobState::Staged,
            Err(error) => JobState::Failed(format!("{error:#}")),
        };
        let job_id = job.id;
        let failed = matches!(job.state, JobState::Failed(_));
        if remux {
            job.step = Step::Metadata;
            job.state = JobState::Pending; // Running again once the remux has started.
            let data = json!({"converter_pid":converter_pid,"staging":job.staging,"creation_time":job.creation_time});
            self.record("INFO", "conversion_encoded", Some(job_id), data)?;
            match self.start_remux(index) {
                Ok(process) => {
                    let s = self.session.as_mut().context("Missing session")?;
                    s.jobs[index].state = JobState::Running;
                    self.active = Some((index, process));
                }
                Err(error) => self.fail_remux(index, &error, "")?,
            }
        } else {
            let mut data = json!({"converter_pid":converter_pid,"state":job.state,"staging":job.staging,
                "output":job.output,"creation_time":job.creation_time});
            // Sizes and the time of each step of an image converted in the app.
            if let Some(outcome) = process.image_outcome() {
                data["image"] = json!(outcome);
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
        self.finish_step()?;
        let job = &self.session.as_ref().context("Missing session")?.jobs[index];
        if failed && job.staging.exists() {
            fs::remove_file(&job.staging)?;
        }
        Ok(())
    }
    /// A finished metadata remux: verify the tag, then replace the staged encode atomically.
    fn finish_remux(&mut self, index: usize, mut process: Conversion) -> Result<()> {
        let s = self.session.as_ref().context("Missing session")?;
        let (job, ffprobe) = (&s.jobs[index], &s.config.ffprobe);
        let target = metadata::remux_path(&job.staging);
        let creation_time = job.creation_time.clone().unwrap_or_default();
        let media = &mut self.media;
        let result = process
            .finish()
            .and_then(|_| {
                ensure!(
                    fs::metadata(&target)?.len() > 0,
                    "ffmpeg produced an empty file"
                );
                fs::OpenOptions::new()
                    .write(true)
                    .open(&target)?
                    .sync_all()?;
                metadata::carries(&media.probe(ffprobe, &target)?, &creation_time)
            })
            // Same folder, so the encode is replaced in one step. Nothing links to it yet.
            .and_then(|_| {
                fs::rename(&target, &job.staging)
                    .context("Cannot replace the staged encode with the remuxed file")
            });
        if let Err(error) = result {
            self.fail_remux(index, &error, &process.output())?;
        } else {
            let s = self.session.as_mut().context("Missing session")?;
            let job = &mut s.jobs[index];
            job.state = JobState::Staged;
            job.step = Step::Convert; // Nothing is left to run for this job.
            let job_id = job.id;
            let data = json!({"staging":job.staging,"creation_time":job.creation_time});
            self.record(
                "INFO",
                "metadata_remux_finished",
                Some(job_id),
                data.clone(),
            )?;
            self.record("INFO", "conversion_staged", Some(job_id), data)?;
        }
        self.finish_step()
    }
    /// Whether `tick` goes on to dispatch a pending job: the batch runs and one is left.
    fn dispatches_next(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.state == BatchState::Running && s.jobs.iter().any(|j| j.state == JobState::Pending)
        })
    }
    /// Settle a pause once no step is running, then checkpoint.
    fn finish_step(&mut self) -> Result<()> {
        if let Some(s) = &mut self.session
            && self.active.is_none()
            && s.state == BatchState::Pausing
        {
            s.state = BatchState::Paused;
        }
        // Keep the staging hard link until completion is durably recorded.
        self.save()
    }
    /// Prepare and launch the next step of a pending job. `None` means its output was
    /// already published before a crash.
    fn start_job(&mut self, index: usize) -> Result<Option<Conversion>> {
        let s = self.session.as_mut().context("Missing session")?;
        if prepare_job(&s.jobs[index])? {
            return Ok(None);
        }
        if s.jobs[index].step == Step::Metadata {
            match self.check_kept_encode(index)? {
                Ok(()) => {
                    let s = self.session.as_ref().context("Missing session")?;
                    let job = &s.jobs[index];
                    let data = json!({"staging":job.staging,"creation_time":job.creation_time});
                    self.record("INFO", "metadata_retry_remux_only", Some(job.id), data)?;
                    return self.start_remux(index).map(Some);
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
        Conversion::spawn(&s.jobs[index], &s.config).map(Some)
    }
    /// Stop an extraction whose output has not grown for `stall_timeout`, and fail it.
    fn watch_stall(&mut self, index: usize) -> Result<()> {
        let Some((_, process)) = self.active.as_mut() else {
            return Ok(());
        };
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
        let (_, mut process) = self.active.take().context("Missing extraction")?;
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
        self.finish_step()?;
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
    fn publish(&self) {
        if let Some(s) = &self.session {
            let _ = self.send.send(Event::Snapshot(Box::new(s.clone())));
        }
    }
    fn save(&self) -> Result<()> {
        if let Some(s) = &self.session {
            session::save(s, &self.checkpoint)?;
            self.record("INFO","checkpoint_saved",None,json!({"state":s.state,"completed":s.completed(),"failed":s.failed(),
                "staged":s.jobs.iter().filter(|j|j.state==JobState::Staged).count(),"total":s.jobs.len(),"checkpoint":self.checkpoint}))?;
        }
        Ok(())
    }
    fn stop(&mut self) -> Result<()> {
        if let Some((index, mut process)) = self.active.take() {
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
            // A stopped remux keeps the finished encode, so resume runs only the remux.
            let partial = match job.step {
                Step::Convert => job.staging.clone(),
                Step::Metadata => metadata::remux_path(&job.staging),
            };
            if job.kind == Kind::Archive {
                // The partly extracted folder; the archive is extracted again from the start,
                // its password attempts too (a password that already worked goes first).
                self.extraction = None;
                archive::remove_folder(&partial)?;
            } else if partial.exists() {
                fs::remove_file(&partial)?;
            }
            job.state = JobState::Pending;
            let data =
                json!({"staging":job.staging,"partial":partial,"step":job.step,"state":job.state});
            self.record("INFO", "partial_removed_requeued", job_id, data)?;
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
        let command_name = command.name();
        let details = match &command {
            Command::Plan(config) => json!({"command":command_name,"config":config}),
            _ => {
                json!({"command":command_name,"before_state":self.session.as_ref().map(|s|s.state)})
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
                self.request_plan(config, None)?;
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
                let (_, config, review) =
                    self.pending_plan.take().context("Missing pending plan")?;
                self.record(
                    "INFO",
                    "path_confirmation_answered",
                    None,
                    json!({"request_id":request_id,"accepted":accepted,"output":review.output}),
                )?;
                if accepted {
                    self.request_plan(config, Some(review))?;
                } else {
                    let _ = self.send.send(Event::PlanCancelled);
                }
            }
            Command::Log { .. } => {}
            Command::Shutdown => {
                self.stop()?;
                self.audio.take();
                self.poll_audio()?;
                self.record("INFO", "engine_stopped", None, json!({}))?;
                return Ok(true);
            }
            Command::Start(mut s) => {
                ensure!(
                    self.active.is_none()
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
                    s.state = if self.active.is_some() {
                        BatchState::Pausing
                    } else {
                        BatchState::Paused
                    };
                }
                self.save()?;
            }
            Command::Resume => {
                if let Some(s) = &self.session {
                    ensure!(
                        s.config.output.is_dir(),
                        "Output folder no longer exists or is not a folder. Edit setup and scan again to confirm folder creation."
                    );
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
            Command::CancelShutdown => self.cancel_shutdown()?,
            Command::RetryFailed => {
                let mut replanned = None;
                let mut appended = None;
                if let Some(s) = &mut self.session {
                    let failed_archives = s
                        .archives()
                        .filter(|j| matches!(j.state, JobState::Failed(_)))
                        .count();
                    // Before any file was attempted, failed archives are extracted again and
                    // the files planned anew. After that, a failed archive is extracted again
                    // and appends only its own files (`append_archive`); failed files rerun.
                    let replan = failed_archives > 0 && s.replannable();
                    ensure!(
                        self.active.is_none()
                            && (matches!(s.state, BatchState::Finished | BatchState::Paused)
                                || (replan && s.state == BatchState::Ready)),
                        "Pause before retrying"
                    );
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
                            if matches!(j.state, JobState::Failed(_)) {
                                j.state = JobState::Pending;
                                j.failure = None;
                                s.completion_notified = false;
                            }
                        }
                        // Archive jobs come first in the queue, so they extract before the
                        // pending files, and their files join the end of it.
                        if failed_archives > 0 {
                            appended = Some(failed_archives);
                        }
                        s.state = BatchState::Paused;
                    }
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
            }
            Command::CloseQueue => {
                ensure!(
                    self.active.is_none(),
                    "Stop or pause the converter before closing the queue"
                );
                if let Some(s) = &mut self.session {
                    // Converted files are regenerable; source inputs are retained.
                    cleanup_workspace(&self.log, s)?;
                    for job in &mut s.jobs {
                        if job.state == JobState::Staged {
                            job.state = JobState::Pending;
                        }
                        job.step = Step::Convert; // Kept encodes went with the workspace.
                    }
                    // Extracted files went with it too: back to before the extraction.
                    reset_extraction(s);
                    s.state = BatchState::Stopped;
                }
                self.save()?;
            }
        }
        self.record("INFO","command_applied",None,json!({"command":command_name,"state":self.session.as_ref().map(|s|s.state),
            "session_schema":self.session.as_ref().map(|s|s.version),
            "workspace":self.session.as_ref().map(|s|workspace::root(&s.config.output,s.id,s.version))}))?;
        if self.pending_plan.is_none() {
            self.publish();
        }
        Ok(false)
    }
    fn tick(&mut self) -> Result<()> {
        // Still running past the deadline: the shutdown was cancelled or blocked elsewhere.
        if self
            .shutdown
            .is_some_and(|p| p.deadline <= self.power.now())
        {
            self.clear_shutdown_record("deadline_passed")?;
        }
        if self.active.is_none() {
            self.progress = None;
        }
        if let Some((index, process)) = self.active.as_mut() {
            let index = *index;
            if !process.done()? {
                let Some(job) = self.session.as_ref().map(|s| &s.jobs[index]) else {
                    return Ok(());
                };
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
                    && self.progress != Some(progress)
                {
                    self.progress = Some(progress);
                    let _ = self.send.send(Event::Progress {
                        job: job.id,
                        progress,
                    });
                }
                if job.kind == Kind::Archive {
                    return self.watch_stall(index);
                }
                return Ok(());
            }
            self.progress = None;
            self.stall = None;
            let (_, process) = self.active.take().context("Missing conversion")?;
            let job = &self.session.as_ref().context("Missing session")?.jobs[index];
            match (job.kind, job.step) {
                (Kind::Archive, _) => self.finish_archive(index, process)?,
                (_, Step::Convert) => self.finish_conversion(index, process)?,
                (_, Step::Metadata) => self.finish_remux(index, process)?,
            }
            if self.active.is_some() {
                self.publish();
                return Ok(()); // The video moved on to its metadata remux.
            }
            // When the next job starts below in this same tick, its snapshot reports both, so
            // the GUI never sees a running batch with nothing running between two files: that
            // gap lasts a whole checkpoint save. Every path below publishes, an error too
            // (`run` stops, which publishes).
            if !self.dispatches_next() {
                self.publish();
            }
        }
        let Some(s) = &mut self.session else {
            return Ok(());
        };
        if s.state == BatchState::Finalizing {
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
                    self.publish();
                    return Err(error); // Keep converted data for a finalization retry.
                }
                job.state = JobState::Completed;
                let data = json!({"staging":job.staging,"output":job.output,
                    "keep_modified_time":keep,"kind":job.kind});
                let job_id = job.id;
                self.record("INFO", "output_published", Some(job_id), data)?;
                self.save()?;
                let job = &self.session.as_ref().context("Missing session")?.jobs[index];
                if job.staging.exists() {
                    fs::remove_file(&job.staging)?;
                }
                self.publish();
                return Ok(());
            }
            // Empty folders of a copy-only batch, after the files, one per tick like them.
            if let Some(folder) = s.folders.first().cloned() {
                let existed = folder.is_dir();
                if let Err(error) = publish_folder(&folder, &s.config.output) {
                    s.state = BatchState::Paused;
                    self.save()?;
                    self.publish();
                    return Err(error);
                }
                s.folders.remove(0);
                let data = json!({"folder":folder,"existed":existed,"left":s.folders.len()});
                self.record("INFO", "folder_published", None, data)?;
                self.save()?;
                self.publish();
                return Ok(());
            }
            s.state = BatchState::Finished;
            self.save()?;
            let finished = self.session.as_ref().context("Missing session")?;
            // Kept only while Retry failed can still run something: failed files and failed
            // archives, which can be extracted again after the batch finished too.
            let retained = finished.retryable() > 0;
            if !retained {
                cleanup_workspace(&self.log, finished)?;
            }
            self.record("INFO","batch_finished",None,json!({"completed":finished.completed(),"failed":finished.failed(),"workspace_retained":retained}))?;
            self.notify_completion()?;
            self.publish();
            return Ok(());
        }
        if s.state != BatchState::Running {
            return Ok(());
        }
        let Some(index) = s.jobs.iter().position(|j| j.state == JobState::Pending) else {
            if s.extracting {
                return self.finish_extraction();
            }
            s.state = BatchState::Finalizing;
            self.save()?;
            self.publish();
            return Ok(());
        };
        ensure!(
            s.config.output.is_dir(),
            "Output folder was removed or replaced. Restore it before resuming."
        );
        workspace::create(s)?;
        if let Some(log) = &self.log {
            log.event(
                "INFO",
                "workspace_ready",
                Some(s.id),
                None,
                json!({"workspace":workspace::root(&s.config.output,s.id,s.version)}),
            )?;
        }
        if s.jobs[index].kind == Kind::Archive {
            match self.start_archive(index)? {
                Ok(process) => {
                    let s = self.session.as_mut().context("Missing session")?;
                    s.jobs[index].state = JobState::Running;
                    self.active = Some((index, process));
                    self.started = Some(Instant::now());
                    self.stall = None;
                }
                Err(failure) => self.fail_archive(index, failure, None, "")?,
            }
            self.save()?;
            self.publish();
            return Ok(());
        }
        let result = self.start_job(index);
        let s = self.session.as_mut().context("Missing session")?;
        let job = &mut s.jobs[index];
        match result {
            Ok(Some(process)) => {
                if let Some(log) = &self.log
                    && job.step == Step::Convert
                {
                    log.event("INFO","job_started",Some(s.id),Some(job.id),json!({"converter_pid":process.id(),"input":job.input,"staging":job.staging,"output":job.output,"kind":job.kind,
                    "executable":match job.kind { Kind::Video => Some(&s.config.handbrake), Kind::Image | Kind::Copy | Kind::Archive => None },
                    "bytes":job.source_size}))?;
                }
                job.state = JobState::Running;
                self.active = Some((index, process));
            }
            Ok(None) => job.state = JobState::Completed,
            Err(error) if job.step == Step::Metadata => self.fail_remux(index, &error, "")?,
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
                job.state = JobState::Failed(format!("{error:#}"));
            }
        }
        self.save()?;
        self.publish();
        Ok(())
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
                while let Ok(command) = self.receive.recv() {
                    if matches!(command, Command::Shutdown) {
                        break;
                    }
                    if matches!(command, Command::Log { .. }) {
                        continue;
                    }
                    let _ = self.send.send(Event::Error(message.clone()));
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
        loop {
            let result = match self.receive.recv_timeout(Duration::from_millis(50)) {
                Ok(command) => self.command(command),
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(false),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = self.stop();
                    break;
                }
            };
            match result {
                Ok(true) => break,
                Err(error) => {
                    let _ = self.record(
                        "ERROR",
                        "engine_error",
                        None,
                        json!({"error":format!("{error:#}"),"source":"command"}),
                    );
                    let _ = self.stop();
                    let _ = self.send.send(Event::Error(format!("{error:#}")));
                }
                _ => {}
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
    let path = workspace::root(&s.config.output, s.id, s.version);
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
        return Ok(false); // The staged encode is kept for the remux.
    }
    if job.staging.exists() {
        fs::remove_file(&job.staging)?;
    }
    fs::create_dir_all(job.staging.parent().context("Missing staging parent")?)?;
    Ok(false)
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
            active: None,
            progress: None,
            log: None,
            pending_plan: None,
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
            ffprobe: "does-not-exist".into(),
            ffmpeg: "does-not-exist".into(),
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
        assert!(a.active.is_none()); // Confirmation scans only; it does not start a converter.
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
        a.active = Some((0, Conversion::sleeping_fixture()));
        a.command(Command::StopAndRequeue).unwrap();
        assert!(a.active.is_none());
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
        a.active = Some((0, Conversion::sleeping_fixture()));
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
    /// Stands in for ffprobe and ffmpeg. A probe answers from `probes` by path; other paths
    /// probe as untagged. A remux copies the encode and tags the copy, or fails like ffmpeg.
    #[derive(Clone, Default)]
    struct FakeMedia {
        calls: Arc<Mutex<Vec<String>>>,
        probes: Arc<Mutex<std::collections::HashMap<PathBuf, String>>>,
        fail_check: bool,
        fail_probe: Arc<Mutex<bool>>,
        fail_remux: Arc<Mutex<bool>>,
        /// The ffmpeg arguments of each remux.
        args: Arc<Mutex<Vec<Vec<String>>>>,
    }
    impl FakeMedia {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        fn tag(&self, path: &std::path::Path, probe: String) {
            self.probes.lock().unwrap().insert(path.into(), probe);
        }
    }
    impl Media for FakeMedia {
        fn check(&mut self, _: &std::path::Path, name: &str) -> Result<()> {
            self.calls.lock().unwrap().push(format!("check {name}"));
            ensure!(!self.fail_check, "fixture: {name} not found");
            Ok(())
        }
        fn probe(&mut self, _: &std::path::Path, path: &std::path::Path) -> Result<String> {
            let name = path.file_name().unwrap().to_string_lossy();
            self.calls.lock().unwrap().push(format!("probe {name}"));
            ensure!(!*self.fail_probe.lock().unwrap(), "fixture: ffprobe failed");
            Ok(self
                .probes
                .lock()
                .unwrap()
                .get(path)
                .cloned()
                .unwrap_or("{}".into()))
        }
        fn remux(&mut self, _: &std::path::Path, remux: &metadata::Remux) -> Result<Conversion> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("remux {}", remux.creation_time));
            self.args.lock().unwrap().push(
                remux
                    .args()
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect(),
            );
            if *self.fail_remux.lock().unwrap() {
                fs::write(remux.target, b"partial")?;
                return Ok(Conversion::exit_fixture(1, "fixture: Invalid data found"));
            }
            fs::copy(remux.encoded, remux.target)?;
            self.tag(remux.target, tagged(remux.creation_time));
            Ok(Conversion::exit_fixture(0, ""))
        }
    }
    const TAKEN: &str = "2021-06-15T08:30:00.000000Z";
    fn tagged(creation_time: &str) -> String {
        format!(r#"{{"streams":[],"format":{{"tags":{{"creation_time":"{creation_time}"}}}}}}"#)
    }
    /// An actor with a log and the given fake tools.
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
        s.state = BatchState::Running;
        a.session = Some(s);
        a.active = Some((0, Conversion::exit_fixture(0, "")));
    }
    /// Tick like the engine loop until no step runs and the batch rests.
    fn settle(a: &mut Actor) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            a.tick().unwrap();
            let busy = a.active.is_some()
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
    #[test]
    fn source_creation_time_is_read_before_the_encoder_starts() {
        for (probe, tag) in [
            (tagged(TAKEN), "format"),
            (
                format!(
                    r#"{{"streams":[{{"tags":{{"creation_time":"{TAKEN}"}}}}],"format":{{}}}}"#
                ),
                "video_stream",
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let media = FakeMedia::default();
            let (mut a, _events) = media_actor(root.path(), &media);
            let s = planned_video(root.path());
            media.tag(&s.jobs[0].input, probe);
            a.session = Some(s);
            a.command(Command::Resume).unwrap();
            a.tick().unwrap();
            assert_eq!(media.calls(), ["probe clip.mp4"]);
            assert_eq!(job(&a).creation_time.as_deref(), Some(TAKEN));
            let read = records(root.path(), "metadata_read");
            assert_eq!(read[0]["data"]["tag"], tag);
            assert_eq!(read[0]["data"]["creation_time"], TAKEN);
            // The fixture HandBrake does not exist, so the encode was attempted after the read.
            assert_eq!(records(root.path(), "job_start_failed").len(), 1);
            let restored = session::load(&a.checkpoint).unwrap();
            assert_eq!(restored.jobs[0].creation_time.as_deref(), Some(TAKEN));
        }
    }
    #[test]
    fn untagged_source_is_staged_and_published_without_a_remux() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        let (mut a, _events) = media_actor(root.path(), &media);
        let s = planned_video(root.path());
        a.session = Some(s);
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        let read = records(root.path(), "metadata_read");
        assert_eq!(read[0]["level"], "INFO");
        assert!(read[0]["data"]["creation_time"].is_null());
        assert_eq!(job(&a).creation_time, None);

        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &media);
        encoded(&mut a, root.path(), None);
        let output = job(&a).output.clone();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(job(&a).state, JobState::Completed);
        assert_eq!(fs::read(output).unwrap(), b"encoded");
        assert!(!media.calls().iter().any(|c| c.starts_with("remux")));
    }
    #[test]
    fn failed_source_read_fails_the_job_before_encoding() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        *media.fail_probe.lock().unwrap() = true;
        let (mut a, _events) = media_actor(root.path(), &media);
        a.session = Some(planned_video(root.path()));
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        let JobState::Failed(error) = &job(&a).state else {
            panic!("expected a failed job");
        };
        assert!(error.contains("was not encoded"), "{error}");
        assert_eq!(records(root.path(), "metadata_read_failed").len(), 1);
        assert!(records(root.path(), "job_started").is_empty());
    }
    #[test]
    fn tagged_encode_is_remuxed_in_staging_before_publish_and_pause_waits_for_it() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        let (mut a, _events) = media_actor(root.path(), &media);
        encoded(&mut a, root.path(), Some(TAKEN));
        let (staging, output) = (job(&a).staging.clone(), job(&a).output.clone());
        let source = fs::read(&job(&a).input).unwrap();
        a.command(Command::Pause).unwrap();
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Pausing);
        while job(&a).step == Step::Convert {
            a.tick().unwrap();
            thread::sleep(Duration::from_millis(10));
        }
        // The encode finished; the remux runs as part of the current file.
        assert_eq!(
            (job(&a).state.clone(), job(&a).step),
            (JobState::Running, Step::Metadata)
        );
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Pausing);
        assert!(!output.exists());
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Paused);
        assert_eq!(
            (job(&a).state.clone(), job(&a).step),
            (JobState::Staged, Step::Convert)
        );
        assert!(!metadata::remux_path(&staging).exists());
        assert!(!output.exists()); // Publication still waits for Finalizing.
        assert_eq!(
            media.calls(),
            [
                format!("remux {TAKEN}"),
                format!("probe {}", filename(&metadata::remux_path(&staging)))
            ]
        );
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(fs::read(&output).unwrap(), b"encoded");
        assert_eq!(fs::read(&job(&a).input).unwrap(), source); // Source untouched.
        for event in [
            "conversion_encoded",
            "metadata_remux_started",
            "metadata_remux_finished",
            "conversion_staged",
            "output_published",
        ] {
            assert_eq!(records(root.path(), event).len(), 1, "{event}");
        }
    }
    fn filename(path: &std::path::Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
    }
    #[test]
    fn remux_keeps_fast_start_only_for_web_optimized_presets() {
        for (preset, faststart) in [
            (
                r#"{"PresetList":[{"PresetName":"Fixture","Optimize":true}]}"#,
                true,
            ),
            (
                r#"{"PresetList":[{"PresetName":"Fixture","Optimize":false}]}"#,
                false,
            ),
        ] {
            let root = tempfile::tempdir().unwrap();
            let media = FakeMedia::default();
            let (mut a, _events) = media_actor(root.path(), &media);
            encoded(&mut a, root.path(), Some(TAKEN));
            fs::write(&a.session.as_ref().unwrap().config.preset, preset).unwrap();
            settle(&mut a);
            assert_eq!(job(&a).state, JobState::Completed);
            let args = media.args.lock().unwrap().clone();
            assert_eq!(args.len(), 1);
            let movflags = args[0].windows(2).any(|w| w == ["-movflags", "+faststart"]);
            assert_eq!(movflags, faststart, "{preset}");
            let started = records(root.path(), "metadata_remux_started");
            assert_eq!(started[0]["data"]["faststart"], faststart);
        }
    }
    #[test]
    fn failed_remux_keeps_the_encode_and_retry_runs_only_the_remux() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        *media.fail_remux.lock().unwrap() = true;
        let (mut a, _events) = media_actor(root.path(), &media);
        encoded(&mut a, root.path(), Some(TAKEN));
        let (staging, output) = (job(&a).staging.clone(), job(&a).output.clone());
        settle(&mut a);
        let s = a.session.as_ref().unwrap();
        assert_eq!((s.state, s.failed()), (BatchState::Finished, 1));
        let JobState::Failed(error) = &job(&a).state else {
            panic!("expected a failed job");
        };
        assert!(error.contains("converted video is kept"), "{error}");
        assert_eq!(job(&a).step, Step::Metadata);
        assert_eq!(fs::read(&staging).unwrap(), b"encoded");
        assert!(!metadata::remux_path(&staging).exists());
        assert!(!output.exists()); // Never published without the tag.
        let failed = records(root.path(), "metadata_remux_failed");
        assert!(
            failed[0]["data"]["stderr_tail"]
                .as_str()
                .unwrap()
                .contains("Invalid data found")
        );
        // The step and the tag survive a restart.
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.jobs[0].step, Step::Metadata);
        assert_eq!(restored.jobs[0].creation_time.as_deref(), Some(TAKEN));
        a.session = Some(restored);
        *media.fail_remux.lock().unwrap() = false;
        media.calls.lock().unwrap().clear();
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(a.session.as_ref().unwrap().state, BatchState::Finished);
        assert_eq!(job(&a).state, JobState::Completed);
        assert_eq!(fs::read(&output).unwrap(), b"encoded");
        // Only the kept encode was checked and remuxed; HandBrake never ran again (its
        // fixture path does not exist, so an encode attempt would have failed the job).
        let calls = media.calls();
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert_eq!(calls[0], format!("probe {}", filename(&staging)));
        assert_eq!(calls[1], format!("remux {TAKEN}"));
        assert!(records(root.path(), "job_started").is_empty());
        assert!(records(root.path(), "job_start_failed").is_empty());
        assert_eq!(records(root.path(), "metadata_retry_remux_only").len(), 1);
    }
    #[test]
    fn missing_kept_encode_falls_back_to_a_full_encode() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        *media.fail_remux.lock().unwrap() = true;
        let (mut a, _events) = media_actor(root.path(), &media);
        encoded(&mut a, root.path(), Some(TAKEN));
        settle(&mut a);
        fs::remove_file(&job(&a).staging).unwrap();
        media.calls.lock().unwrap().clear();
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        a.tick().unwrap();
        let missing = records(root.path(), "metadata_encode_missing");
        assert_eq!(missing[0]["level"], "WARN");
        assert!(
            missing[0]["data"]["reason"]
                .as_str()
                .unwrap()
                .contains("missing")
        );
        assert_eq!(job(&a).step, Step::Convert);
        // The source is read again, then the encoder is launched (and fails in this fixture).
        assert_eq!(media.calls(), ["probe clip.mp4"]);
        assert_eq!(records(root.path(), "job_start_failed").len(), 1);
        assert!(!media.calls().iter().any(|c| c.starts_with("remux")));
    }
    #[test]
    fn broken_ffprobe_at_retry_keeps_the_encode() {
        let root = tempfile::tempdir().unwrap();
        let mut media = FakeMedia::default();
        *media.fail_remux.lock().unwrap() = true;
        let (mut a, _events) = media_actor(root.path(), &media);
        encoded(&mut a, root.path(), Some(TAKEN));
        settle(&mut a);
        *media.fail_probe.lock().unwrap() = true;
        media.fail_check = true;
        a.media = Box::new(media.clone());
        a.command(Command::RetryFailed).unwrap();
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert!(matches!(job(&a).state, JobState::Failed(_)));
        assert_eq!(job(&a).step, Step::Metadata);
        assert_eq!(fs::read(&job(&a).staging).unwrap(), b"encoded");
        assert!(records(root.path(), "metadata_encode_missing").is_empty());
    }
    #[test]
    fn stop_during_the_remux_keeps_the_encode_for_resume() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia::default();
        let (mut a, _events) = media_actor(root.path(), &media);
        encoded(&mut a, root.path(), Some(TAKEN));
        let staging = job(&a).staging.clone();
        let s = a.session.as_mut().unwrap();
        s.jobs[0].step = Step::Metadata;
        fs::write(metadata::remux_path(&staging), b"partial").unwrap();
        a.active = Some((0, Conversion::sleeping_fixture()));
        a.command(Command::StopAndRequeue).unwrap();
        assert!(a.active.is_none());
        let restored = session::load(&a.checkpoint).unwrap();
        assert_eq!(restored.state, BatchState::Paused);
        assert_eq!(
            (restored.jobs[0].state.clone(), restored.jobs[0].step),
            (JobState::Pending, Step::Metadata)
        );
        assert_eq!(fs::read(&staging).unwrap(), b"encoded");
        assert!(!metadata::remux_path(&staging).exists());
        a.session = Some(restored);
        a.command(Command::Resume).unwrap();
        settle(&mut a);
        assert_eq!(job(&a).state, JobState::Completed);
        assert!(records(root.path(), "job_started").is_empty());
        assert_eq!(fs::read(&job(&a).output).unwrap(), b"encoded");
    }
    #[test]
    fn scan_checks_ffprobe_and_ffmpeg_only_when_videos_are_queued() {
        let root = tempfile::tempdir().unwrap();
        let media = FakeMedia {
            fail_check: true,
            ..FakeMedia::default()
        };
        let (mut a, _events) = media_actor(root.path(), &media);
        let config = planned_video(root.path()).config;
        let error = a.command(Command::Plan(config)).unwrap_err().to_string();
        assert!(error.contains("ffprobe is needed"), "{error}");
        assert!(a.session.is_none());
        assert_eq!(
            records(root.path(), "metadata_tool_checked")[0]["level"],
            "ERROR"
        );

        let images = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(images.path(), &media);
        media.calls.lock().unwrap().clear();
        let config = planned(images.path()).config;
        a.command(Command::Plan(config)).unwrap();
        assert!(a.session.is_some());
        assert!(media.calls().is_empty());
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
        for step in ["read_ms", "decode_ms", "resize_ms", "encode_ms", "write_ms"] {
            assert!(image[step].as_f64().is_some(), "{step}");
        }
    }
    #[test]
    fn pause_waits_for_an_image_and_force_stop_requeues_it() {
        let root = tempfile::tempdir().unwrap();
        let (mut a, _events) = media_actor(root.path(), &FakeMedia::default());
        let config = planned_images(root.path()).config;
        a.command(Command::Plan(config)).unwrap();
        a.command(Command::Resume).unwrap();
        a.tick().unwrap(); // The first image starts.
        assert!(a.active.is_some());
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
        a.active = Some((1, Conversion::unfinished_image_fixture(&staging)));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !staging.exists() {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        a.command(Command::StopAndRequeue).unwrap();
        assert!(a.active.is_none());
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
        // Any tool check would fail the scan.
        let media = FakeMedia {
            fail_check: true,
            ..FakeMedia::default()
        };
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
        a.active = Some((0, Conversion::slow_copy_fixture(&staging, size)));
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
        a.active = Some((0, Conversion::slow_copy_fixture(&staging, 1 << 30)));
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
        assert!(a.active.is_none());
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
    /// An actor with a log, the fake 7-Zip and fake ffprobe/ffmpeg.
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
        assert!(a.active.is_none());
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
    #[test]
    fn the_scan_checks_7zip_only_for_archives_and_refuses_when_it_fails() {
        let root = tempfile::tempdir().unwrap();
        let fake = FakeArchiver {
            fail_check: true,
            ..FakeArchiver::default()
        };
        let (mut a, _events) = archive_actor(root.path(), &fake);
        let config = archive_config(root.path(), &["a.zip", "b.txt"]);
        let error = a.command(Command::Plan(config.clone())).unwrap_err();
        assert!(
            format!("{error:#}").contains("7-Zip is needed"),
            "{error:#}"
        );
        assert!(a.session.is_none());
        assert!(!root.path().join(".batch-mover-temp").exists());
        assert_eq!(
            records(root.path(), "archive_tool_checked")[0]["level"],
            "ERROR"
        );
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
        assert!(a.active.is_none() && a.extraction.is_none());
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
        assert_eq!(a.active.as_ref().map(|(i, _)| *i), Some(0));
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
}
