use crate::{
    diagnostics::Log,
    model::*,
    paths, planner,
    power::{self, Abort, PendingShutdown, Power},
    session, sound,
    worker::Conversion,
    workspace,
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    fs,
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, SystemTime},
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
    Snapshot(Session),
    /// Live encode progress for a running video job. Sent only when it changes and
    /// never written to the checkpoint.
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
                shutdown: None,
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
    /// Shutdown scheduled by this app and not yet cancelled or past its deadline.
    shutdown: Option<PendingShutdown>,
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
        let planned = planner::plan(config)?; // Validate all destinations before creation.
        review.prepare_output()?;
        if let Some(previous) = &self.session {
            cleanup_workspace(&self.log, previous)?;
        }
        self.session = Some(planned);
        self.save()?;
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
            let _ = self.send.send(Event::Snapshot(s.clone()));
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
            let s = self.session.as_mut().context("Missing active session")?;
            let job = &mut s.jobs[index];
            if job.staging.exists() {
                fs::remove_file(&job.staging)?;
            }
            job.state = JobState::Pending;
            let data = json!({"staging":job.staging,"state":job.state});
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
                if let Some(s) = &mut self.session {
                    ensure!(
                        self.active.is_none()
                            && matches!(s.state, BatchState::Finished | BatchState::Paused),
                        "Pause before retrying"
                    );
                    for j in &mut s.jobs {
                        if matches!(j.state, JobState::Failed(_)) {
                            j.state = JobState::Pending;
                            s.completion_notified = false;
                        }
                    }
                    s.state = BatchState::Paused;
                }
                self.save()?;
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
                    }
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
            if process.poll()?.is_none() {
                if let Some(job) = self.session.as_ref().map(|s| &s.jobs[*index])
                    && job.kind == Kind::Video
                    && let Some(progress) = process.progress()
                    && self.progress != Some(progress)
                {
                    self.progress = Some(progress);
                    let _ = self.send.send(Event::Progress {
                        job: job.id,
                        progress,
                    });
                }
                return Ok(());
            }
            self.progress = None;
            let index = *index;
            let (_, mut process) = self.active.take().context("Missing conversion")?;
            let s = self.session.as_mut().context("Missing session")?;
            let job = &mut s.jobs[index];
            let converter_pid = process.id();
            let result = process.finish(job.kind, job.id).and_then(|_| {
                ensure!(
                    fs::metadata(&job.staging)?.len() > 0,
                    "Converter produced an empty file"
                );
                fs::OpenOptions::new()
                    .write(true)
                    .open(&job.staging)?
                    .sync_all()?;
                Ok(())
            });
            job.state = match result {
                Ok(()) => JobState::Staged,
                Err(error) => JobState::Failed(format!("{error:#}")),
            };
            if s.state == BatchState::Pausing {
                s.state = BatchState::Paused;
            }
            let data = json!({"converter_pid":converter_pid,"state":job.state,"staging":job.staging,"output":job.output});
            let job_id = job.id;
            let failed = matches!(job.state, JobState::Failed(_));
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
            // Keep the staging hard link until completion is durably recorded.
            self.save()?;
            let job = &self.session.as_ref().context("Missing session")?.jobs[index];
            if matches!(job.state, JobState::Failed(_)) && job.staging.exists() {
                fs::remove_file(&job.staging)?;
            }
            self.publish();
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
                if let Err(error) = publish_output(job, &s.config.output) {
                    s.state = BatchState::Paused;
                    self.save()?;
                    self.publish();
                    return Err(error); // Keep converted data for a finalization retry.
                }
                job.state = JobState::Completed;
                let data = json!({"staging":job.staging,"output":job.output});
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
            s.state = BatchState::Finished;
            self.save()?;
            let finished = self.session.as_ref().context("Missing session")?;
            if finished.failed() == 0 {
                cleanup_workspace(&self.log, finished)?;
            }
            self.record("INFO","batch_finished",None,json!({"completed":finished.completed(),"failed":finished.failed(),"workspace_retained":finished.failed()>0}))?;
            self.notify_completion()?;
            self.publish();
            return Ok(());
        }
        if s.state != BatchState::Running {
            return Ok(());
        }
        let Some(index) = s.jobs.iter().position(|j| j.state == JobState::Pending) else {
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
        let job = &mut s.jobs[index];
        let result = prepare_job(job).and_then(|recovered| {
            if recovered {
                return Ok(None);
            }
            Conversion::spawn(job, &s.config).map(Some)
        });
        match result {
            Ok(Some(process)) => {
                if let Some(log) = &self.log {
                    log.event("INFO","job_started",Some(s.id),Some(job.id),json!({"converter_pid":process.id(),"input":job.input,"staging":job.staging,"output":job.output,"kind":job.kind,
                    "executable":if job.kind==Kind::Image { &s.config.python } else { &s.config.handbrake }}))?;
                }
                job.state = JobState::Running;
                self.active = Some((index, process));
            }
            Ok(None) => job.state = JobState::Completed,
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
                // A checkpoint/IO failure halts scheduling; never silently continue.
                let _ = self.stop();
                let _ = self.send.send(Event::Error(format!("{error:#}")));
            }
        }
        let _ = self.send.send(Event::Closed);
    }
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
    if job.staging.exists() {
        fs::remove_file(&job.staging)?;
    }
    fs::create_dir_all(job.staging.parent().context("Missing staging parent")?)?;
    Ok(false)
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
        fs::metadata(&job.staging)?.len() > 0,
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
            shutdown: None,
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
        planner::plan(Config {
            input,
            output: root.join("out"),
            python: "does-not-exist".into(),
            handbrake: "does-not-exist".into(),
            preset: "".into(),
            quality: 85,
            resolution: [2000, 2000],
            reorganize: false,
            rename: false,
            sound: SoundSettings::silent(),
            shutdown: ShutdownSettings::default(),
        })
        .unwrap()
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
        a.tick().unwrap();
        assert!(matches!(
            a.session.as_ref().unwrap().jobs[0].state,
            JobState::Failed(_)
        ));
        a.tick().unwrap();
        a.tick().unwrap();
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
}
