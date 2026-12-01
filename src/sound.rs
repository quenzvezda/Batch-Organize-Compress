use crate::model::SoundSettings;
use anyhow::{Context, Result, ensure};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
};
use uuid::Uuid;

pub struct Report {
    pub event: &'static str,
    pub batch: Option<Uuid>,
    pub request: Uuid,
    pub repeats: u8,
    pub error: Option<String>,
}
struct Request {
    settings: SoundSettings,
    batch: Option<Uuid>,
    id: Uuid,
}
pub struct Player {
    sender: Option<SyncSender<Request>>,
    stopping: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Player {
    pub fn spawn(report: impl Fn(Report) + Send + 'static) -> Self {
        Self::with_backend(play_once, report)
    }
    pub(crate) fn with_backend(
        play: impl Fn() -> Result<()> + Send + 'static,
        report: impl Fn(Report) + Send + 'static,
    ) -> Self {
        let (sender, receive) = mpsc::sync_channel::<Request>(1);
        let stopping = Arc::new(AtomicBool::new(false));
        let flag = stopping.clone();
        let thread = thread::spawn(move || {
            while let Ok(request) = receive.recv() {
                if flag.load(Ordering::Acquire) {
                    break;
                }
                let notify = |event, error| {
                    report(Report {
                        event,
                        batch: request.batch,
                        request: request.id,
                        repeats: request.settings.repeats,
                        error,
                    })
                };
                notify("sound_started", None);
                let mut error = None;
                for _ in 0..request.settings.repeats {
                    if flag.load(Ordering::Acquire) {
                        break;
                    }
                    if let Err(e) = play() {
                        error = Some(format!("{e:#}"));
                        break;
                    }
                }
                notify(
                    if error.is_some() {
                        "sound_failed"
                    } else if flag.load(Ordering::Acquire) {
                        "sound_cancelled"
                    } else {
                        "sound_finished"
                    },
                    error,
                );
            }
        });
        Self {
            sender: Some(sender),
            stopping,
            thread: Some(thread),
        }
    }
    pub fn enqueue(&self, settings: SoundSettings, batch: Option<Uuid>) -> Result<()> {
        settings.validate()?;
        if !settings.enabled {
            return Ok(());
        }
        self.sender
            .as_ref()
            .context("Sound player has stopped")?
            .try_send(Request {
                settings,
                batch,
                id: Uuid::new_v4(),
            })
            .context("Sound player is busy; try again shortly")?;
        Ok(())
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(windows)]
fn play_once() -> Result<()> {
    use windows_sys::Win32::Media::Audio::{PlaySoundA, SND_MEMORY, SND_NODEFAULT, SND_SYNC};
    static WAVE: &[u8] = include_bytes!("../assets/audio/complete.wav");
    // SAFETY: SND_MEMORY reads the embedded WAVE bytes. Static storage remains
    // valid for the entire synchronous call; this function runs on the audio thread.
    let played = unsafe {
        PlaySoundA(
            WAVE.as_ptr(),
            std::ptr::null_mut(),
            SND_MEMORY | SND_SYNC | SND_NODEFAULT,
        )
    };
    ensure!(
        played != 0,
        "Windows could not play the completion sound. Check your audio device and volume."
    );
    Ok(())
}
#[cfg(not(windows))]
fn play_once() -> Result<()> {
    anyhow::bail!("Completion sound is currently supported on Windows only")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn worker_repeats_without_blocking_caller_and_reports_failure() {
        let (release, wait) = mpsc::channel();
        let (events, reports) = mpsc::channel();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = count.clone();
        let player = Player::with_backend(
            move || {
                wait.recv().unwrap();
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            },
            move |r| {
                events.send(r.event).unwrap();
            },
        );
        player
            .enqueue(
                SoundSettings {
                    enabled: true,
                    repeats: 3,
                },
                Some(Uuid::new_v4()),
            )
            .unwrap();
        assert_eq!(
            reports.recv_timeout(Duration::from_secs(2)).unwrap(),
            "sound_started"
        );
        assert_eq!(count.load(Ordering::Relaxed), 0);
        for _ in 0..3 {
            release.send(()).unwrap();
        }
        assert_eq!(
            reports.recv_timeout(Duration::from_secs(2)).unwrap(),
            "sound_finished"
        );
        assert_eq!(count.load(Ordering::Relaxed), 3);
        drop(player);
        let (events, reports) = mpsc::channel();
        let player = Player::with_backend(
            || anyhow::bail!("device unavailable"),
            move |r| {
                events.send(r).unwrap();
            },
        );
        player.enqueue(SoundSettings::default(), None).unwrap();
        reports.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            reports
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .error
                .unwrap()
                .contains("device unavailable")
        );
    }
    #[test]
    fn disabled_and_invalid_settings_do_not_play() {
        let player = Player::with_backend(|| panic!("must not play"), |_| {});
        player.enqueue(SoundSettings::silent(), None).unwrap();
        assert!(
            player
                .enqueue(
                    SoundSettings {
                        enabled: true,
                        repeats: 0
                    },
                    None
                )
                .is_err()
        );
        assert!(
            player
                .enqueue(
                    SoundSettings {
                        enabled: true,
                        repeats: 11
                    },
                    None
                )
                .is_err()
        );
    }
}
