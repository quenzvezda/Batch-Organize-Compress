//! How many image and copy jobs run at once. `Controller` is pure logic: it turns load
//! samples (system CPU, this process's CPU, free memory) into a limit, so it is tested with
//! synthetic samples. `System` samples Windows; `Sampler` lets tests inject their own.
//! The model and its numbers are in docs/rust-engine.md#parallel-image-and-copy-jobs.

/// Load over one sampling interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Load {
    /// Share of all logical processors that were busy, 0..=1.
    pub system: f64,
    /// Share of all logical processors this process used, 0..=1.
    pub own: f64,
    /// Available and total physical memory in bytes.
    pub available_memory: u64,
    pub total_memory: u64,
}
impl Load {
    /// Logical processors kept busy by other programs.
    pub fn other_cores(&self, cores: usize) -> f64 {
        (self.system - self.own).max(0.0) * cores as f64
    }
}

/// Where load samples come from.
pub trait Sampler: Send {
    /// The load since the previous call. `None` on the first call (no interval yet) or when
    /// the platform offers no figures.
    fn sample(&mut self) -> Option<Load>;
    /// Available and total physical memory now, when known.
    fn memory(&mut self) -> Option<(u64, u64)>;
}

/// The memory kept free for the rest of the system: a tenth of it, at least 1 GiB. Below
/// this the controller halves the limit, and no job starts that would eat into it.
pub fn reserve(total_memory: u64) -> u64 {
    (total_memory / 10).max(1 << 30)
}

/// Memory an image or copy job may still claim on top of `reserved` (what the jobs in
/// flight are estimated to use), given what is available now. The jobs in flight are
/// counted in full even when part of their memory is already allocated, and so already
/// missing from `available`: this errs on the side of starting fewer jobs.
pub fn fits(estimate: u64, reserved: u64, memory: Option<(u64, u64)>) -> bool {
    let Some((available, total)) = memory else {
        return true;
    };
    reserved + estimate <= available.saturating_sub(reserve(total))
}

/// Estimated memory of a copy: its 1 MiB buffer and the rest of the thread.
pub const COPY_ESTIMATE: u64 = 2 << 20;

/// The default upper limit in Auto: every logical processor but one (for the GUI, the
/// engine and the user), at most 16, at least 1.
pub fn auto_max(cores: usize) -> usize {
    cores.saturating_sub(1).clamp(1, 16)
}

/// The logical processors this process may run on.
pub fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Intervals after a decrease before the limit rises again.
const HOLD: u32 = 2;

/// A change of the limit and the load that caused it, for the log.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decision {
    pub from: usize,
    pub to: usize,
    pub reason: Reason,
    pub load: Option<Load>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A run starts: the limit jumps to what the latest sample allows.
    Start,
    /// Other programs left headroom: one more.
    Headroom,
    /// Other programs need the processors: down at once to what is left.
    OtherLoad,
    /// Less free memory than `reserve`: halved.
    Memory,
    /// The setting changed to Auto during a run: the limit the latest sample allows.
    Setting,
}
impl Reason {
    pub fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Headroom => "headroom",
            Self::OtherLoad => "other_load",
            Self::Memory => "memory",
            Self::Setting => "setting",
        }
    }
}

/// The adaptive limit. `cores` are the logical processors; the limit stays in `1..=max`.
///
/// With `other` the processors other programs keep busy, `available = cores - other`:
/// - the limit drops at once to `round(available)` when it is above that;
/// - it rises by one per interval while `limit + 1 <= available - 0.5`, i.e. with half a
///   processor to spare, and not for `HOLD` intervals after a decrease;
/// - between the two it stays (hysteresis of one processor);
/// - free memory below `reserve` halves it at once, and below twice `reserve` it does not
///   rise.
///
/// A lower limit never stops a job: the engine only starts no new one above it.
#[derive(Debug, Clone)]
pub struct Controller {
    cores: usize,
    max: usize,
    limit: usize,
    hold: u32,
}
impl Controller {
    pub fn new(cores: usize, max: usize) -> Self {
        let max = max.max(1);
        Self {
            cores: cores.max(1),
            max,
            limit: max.div_ceil(2),
            hold: 0,
        }
    }
    pub fn limit(&self) -> usize {
        self.limit
    }
    pub fn max(&self) -> usize {
        self.max
    }
    fn clamp(&self, n: f64) -> usize {
        (n.max(1.0) as usize).clamp(1, self.max)
    }
    /// The highest limit the load allows without a decrease.
    fn allowed(&self, load: &Load) -> usize {
        self.clamp((self.cores as f64 - load.other_cores(self.cores) + 0.5).floor())
    }
    /// A run starts with nothing of it in flight: take the limit the latest sample allows
    /// (halved under memory pressure), or keep the current one without a sample.
    pub fn start(&mut self, load: Option<Load>) -> Decision {
        let from = self.limit;
        if let Some(load) = load {
            self.limit = self.allowed(&load);
            if load.available_memory < reserve(load.total_memory) {
                self.limit = (self.limit / 2).max(1);
            }
        }
        self.hold = 0;
        Decision {
            from,
            to: self.limit,
            reason: Reason::Start,
            load,
        }
    }
    /// One interval's sample. Returns the change, if the limit changed.
    pub fn update(&mut self, load: Load) -> Option<Decision> {
        let from = self.limit;
        let reserve = reserve(load.total_memory);
        let decision = |to, reason| Decision {
            from,
            to,
            reason,
            load: Some(load),
        };
        if load.available_memory < reserve && self.limit > 1 {
            self.limit = (self.limit / 2).max(1);
            self.hold = HOLD;
            return Some(decision(self.limit, Reason::Memory));
        }
        let allowed = self.allowed(&load);
        if allowed < self.limit {
            self.limit = allowed;
            self.hold = HOLD;
            return Some(decision(self.limit, Reason::OtherLoad));
        }
        if self.hold > 0 {
            self.hold -= 1;
            return None;
        }
        let spare = self.cores as f64 - load.other_cores(self.cores) - 0.5;
        if self.limit < self.max
            && (self.limit + 1) as f64 <= spare
            && load.available_memory >= 2 * reserve
        {
            self.limit += 1;
            return Some(decision(self.limit, Reason::Headroom));
        }
        None
    }
}

/// Load samples from Windows: `GetSystemTimes` for all processors, `GetProcessTimes` for
/// this process, `GlobalMemoryStatusEx` for memory.
#[derive(Default)]
pub struct System {
    /// Idle, total (kernel + user, which includes idle) and this process's busy time of the
    /// previous sample, in 100 ns units.
    last: Option<(u64, u64, u64)>,
}
#[cfg(windows)]
fn filetime(time: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}
#[cfg(windows)]
impl System {
    fn times() -> Option<(u64, u64, u64)> {
        use windows_sys::Win32::{Foundation::FILETIME, System::Threading::*};
        let zero = || FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut idle, mut kernel, mut user) = (zero(), zero(), zero());
        let (mut created, mut exited, mut own_kernel, mut own_user) =
            (zero(), zero(), zero(), zero());
        // SAFETY: valid pointers to FILETIMEs for the duration of the calls; the process
        // pseudo-handle needs no closing.
        let ok = unsafe {
            GetSystemTimes(&mut idle, &mut kernel, &mut user) != 0
                && GetProcessTimes(
                    GetCurrentProcess(),
                    &mut created,
                    &mut exited,
                    &mut own_kernel,
                    &mut own_user,
                ) != 0
        };
        ok.then(|| {
            (
                filetime(idle),
                filetime(kernel) + filetime(user),
                filetime(own_kernel) + filetime(own_user),
            )
        })
    }
}
impl Sampler for System {
    #[cfg(windows)]
    fn sample(&mut self) -> Option<Load> {
        let now = Self::times()?;
        let previous = self.last.replace(now)?;
        let total = now.1.saturating_sub(previous.1);
        if total == 0 {
            return None;
        }
        let idle = now.0.saturating_sub(previous.0);
        let own = now.2.saturating_sub(previous.2);
        let (available_memory, total_memory) = self.memory()?;
        Some(Load {
            system: (total.saturating_sub(idle) as f64 / total as f64).clamp(0.0, 1.0),
            own: (own as f64 / total as f64).clamp(0.0, 1.0),
            available_memory,
            total_memory,
        })
    }
    #[cfg(not(windows))]
    fn sample(&mut self) -> Option<Load> {
        let _ = self.last;
        None
    }
    #[cfg(windows)]
    fn memory(&mut self) -> Option<(u64, u64)> {
        use windows_sys::Win32::System::SystemInformation::*;
        // SAFETY: a zeroed MEMORYSTATUSEX with its length set, as the call requires.
        unsafe {
            let mut status: MEMORYSTATUSEX = std::mem::zeroed();
            status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            (GlobalMemoryStatusEx(&mut status) != 0)
                .then_some((status.ullAvailPhys, status.ullTotalPhys))
        }
    }
    #[cfg(not(windows))]
    fn memory(&mut self) -> Option<(u64, u64)> {
        None
    }
}

/// Lower the calling thread to below-normal CPU priority, so other programs at normal
/// priority get the processors first. Not background mode, which would lower the I/O
/// priority too.
pub fn below_normal() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::*;
        // SAFETY: the pseudo-handle of the current thread, valid for the call.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GIB: u64 = 1 << 30;
    /// A sample with `other` processors of 12 used by other programs and `own` by us.
    fn load(other: f64, own: f64, available_gib: u64) -> Load {
        Load {
            system: (other + own) / 12.0,
            own: own / 12.0,
            available_memory: available_gib * GIB,
            total_memory: 32 * GIB,
        }
    }
    fn idle() -> Load {
        load(0.2, 0.0, 16)
    }
    #[test]
    fn idle_ramps_up_one_per_interval_to_max() {
        let mut c = Controller::new(12, auto_max(12));
        assert_eq!(c.max(), 11);
        // A run that starts under load begins low ...
        assert_eq!(c.start(Some(load(10.0, 0.0, 16))).to, 2);
        // ... and rises by one per idle interval, our own work not counting as load.
        let mut seen = vec![c.limit()];
        for _ in 0..12 {
            let own = c.limit() as f64;
            if let Some(d) = c.update(load(0.2, own, 16)) {
                assert_eq!((d.to, d.reason), (d.from + 1, Reason::Headroom));
            }
            seen.push(c.limit());
        }
        assert_eq!(seen, [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 11, 11, 11]);
        // An idle start goes straight to the maximum.
        let mut c = Controller::new(12, 11);
        assert_eq!(c.start(Some(idle())).to, 11);
        // Without a sample the start keeps half the maximum.
        let mut c = Controller::new(12, 11);
        assert_eq!(c.start(None).to, 6);
    }
    #[test]
    fn other_load_drops_the_limit_at_once_and_recovery_waits() {
        let mut c = Controller::new(12, 11);
        c.start(Some(idle()));
        // A program spins on all 12 processors at normal priority: ours get starved.
        let d = c.update(load(11.5, 0.5, 16)).unwrap();
        assert_eq!((d.from, d.to, d.reason), (11, 1, Reason::OtherLoad));
        assert!(d.load.unwrap().other_cores(12) > 11.0);
        // Half the machine busy elsewhere.
        let mut c = Controller::new(12, 11);
        c.start(Some(idle()));
        assert_eq!(c.update(load(6.0, 5.0, 16)).unwrap().to, 6);
        // The load ends: two intervals of hold, then one per interval.
        assert_eq!(c.update(load(0.0, 6.0, 16)), None);
        assert_eq!(c.update(load(0.0, 6.0, 16)), None);
        assert_eq!(c.update(load(0.0, 6.0, 16)).unwrap().to, 7);
        assert_eq!(c.update(load(0.0, 7.0, 16)).unwrap().to, 8);
    }
    #[test]
    fn memory_pressure_halves_the_limit_and_blocks_increases() {
        let mut c = Controller::new(12, 11);
        c.start(Some(idle()));
        // 2 GiB free of 32: below the 3.2 GiB reserve.
        let d = c.update(load(0.0, 11.0, 2)).unwrap();
        assert_eq!((d.to, d.reason), (5, Reason::Memory));
        assert_eq!(c.update(load(0.0, 5.0, 2)).unwrap().to, 2);
        assert_eq!(c.update(load(0.0, 2.0, 2)).unwrap().to, 1);
        // Never below one.
        assert_eq!(c.update(load(0.0, 1.0, 1)), None);
        assert_eq!(c.limit(), 1);
        // Free memory between one and two reserves: no decrease, no increase.
        for _ in 0..5 {
            assert_eq!(c.update(load(0.0, 1.0, 5)), None);
        }
        assert_eq!(c.update(load(0.0, 1.0, 7)).unwrap().to, 2);
        // A start under pressure halves what the processors would allow.
        let mut c = Controller::new(12, 11);
        assert_eq!(c.start(Some(load(0.0, 0.0, 2))).to, 5);
    }
    #[test]
    fn hysteresis_holds_the_limit_in_the_band_between_drop_and_rise() {
        let mut c = Controller::new(12, 11);
        c.start(Some(load(4.0, 0.0, 16)));
        assert_eq!(c.limit(), 8);
        // Other load wobbling between 3.6 and 4.4 processors changes nothing: 8 stays
        // within round(12 - 4.4) = 8 and below 12 - 3.6 - 0.5 = 7.9 + 1.
        for other in [3.6, 4.4, 3.8, 4.2, 3.6, 4.4] {
            assert_eq!(c.update(load(other, 8.0, 16)), None, "{other}");
        }
        // 4.6 processors leave round(7.4) = 7.
        assert_eq!(c.update(load(4.6, 7.0, 16)).unwrap().to, 7);
        for other in [4.4, 3.6, 4.4, 3.8] {
            let d = c.update(load(other, 7.0, 16));
            assert!(d.is_none_or(|d| d.to <= 8), "{other}");
        }
    }
    #[test]
    fn the_limit_stays_within_one_and_max() {
        let mut c = Controller::new(4, auto_max(4));
        assert_eq!(c.max(), 3);
        assert_eq!(c.start(Some(load(30.0, 0.0, 16))).to, 1);
        for _ in 0..10 {
            c.update(load(0.0, 0.0, 16));
        }
        assert_eq!(c.limit(), 3);
        assert_eq!(auto_max(1), 1);
        assert_eq!(auto_max(64), 16);
        assert_eq!(Controller::new(1, 0).max(), 1);
    }
    #[test]
    fn the_memory_budget_keeps_the_reserve_free() {
        let mib = 1 << 20;
        let memory = Some((8 * GIB, 32 * GIB)); // 8 GiB free, 3.2 GiB reserve.
        assert!(fits(4 * GIB, 0, memory));
        assert!(fits(2 * GIB, 2 * GIB, memory));
        assert!(!fits(2 * GIB, 3 * GIB, memory));
        // Little free memory: nothing more fits; the engine still runs one job.
        assert!(!fits(mib, 0, Some((GIB / 2, 4 * GIB))));
        // Unknown memory never blocks.
        assert!(fits(u64::MAX / 2, 0, None));
        assert_eq!(reserve(4 * GIB), GIB);
    }
    #[test]
    #[cfg(windows)]
    fn the_system_sampler_reports_plausible_figures() {
        let mut s = System::default();
        assert_eq!(s.sample(), None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        while std::time::Instant::now() < deadline {
            std::hint::black_box((0..1000).sum::<u64>());
        }
        let load = s.sample().unwrap();
        assert!((0.0..=1.0).contains(&load.system) && load.own <= 1.0);
        assert!(load.available_memory > 0 && load.available_memory <= load.total_memory);
        below_normal();
    }
}
