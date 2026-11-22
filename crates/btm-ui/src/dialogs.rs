//! Dialog logic that needs no Slint types: signal list, affinity selection, nice presets and the
//! error-dialog text built from `ActionError`.
use btm_core::error::ActionError;
use btm_core::model::{CoreClass, Device, Group};
use btm_core::process::Pid;
use btm_core::traits::{CpuSet, IoClass, Signal};

/// Signals offered directly in the context menu.
pub const COMMON_SIGNALS: [Signal; 13] = [
    Signal::Hup,
    Signal::Int,
    Signal::Quit,
    Signal::Term,
    Signal::Kill,
    Signal::Stop,
    Signal::Cont,
    Signal::Tstp,
    Signal::Usr1,
    Signal::Usr2,
    Signal::Winch,
    Signal::Pipe,
    Signal::Alrm,
];

pub fn signal_from_number(n: i32) -> Signal {
    COMMON_SIGNALS.iter().copied().find(|s| s.number() == n).unwrap_or(Signal::Other(n))
}

fn describe(n: i32) -> &'static str {
    match n {
        1 => "Hangup detected on controlling terminal",
        2 => "Interrupt from keyboard",
        3 => "Quit from keyboard (core dump)",
        4 => "Illegal instruction",
        5 => "Trace / breakpoint trap",
        6 => "Abort",
        7 => "Bus error",
        8 => "Floating-point exception",
        9 => "Kill (cannot be caught or ignored)",
        10 => "User-defined signal 1",
        11 => "Invalid memory reference",
        12 => "User-defined signal 2",
        13 => "Broken pipe",
        14 => "Timer expired",
        15 => "Terminate (asks the process to exit)",
        17 => "Child stopped or terminated",
        18 => "Continue if stopped",
        19 => "Stop (cannot be caught or ignored)",
        20 => "Stop typed at terminal",
        21 => "Terminal input for background process",
        22 => "Terminal output for background process",
        23 => "Urgent condition on socket",
        24 => "CPU time limit exceeded",
        25 => "File size limit exceeded",
        26 => "Virtual alarm clock",
        27 => "Profiling timer expired",
        28 => "Window resize",
        29 => "I/O now possible",
        30 => "Power failure",
        31 => "Bad system call",
        34 => "Real-time signal minimum (SIGRTMIN)",
        64 => "Real-time signal maximum (SIGRTMAX)",
        35..=63 => "Real-time signal",
        _ => "",
    }
}

/// Every Linux signal number 1..=64 (excluding 16 and 32/33, which libc reserves), with name and description.
pub fn all_signals() -> Vec<(i32, String, String)> {
    (1..=64)
        .filter(|n| !matches!(n, 16 | 32 | 33))
        .map(|n| {
            let name = match n {
                4 => "SIGILL".to_string(),
                5 => "SIGTRAP".into(),
                6 => "SIGABRT".into(),
                7 => "SIGBUS".into(),
                8 => "SIGFPE".into(),
                11 => "SIGSEGV".into(),
                17 => "SIGCHLD".into(),
                21 => "SIGTTIN".into(),
                22 => "SIGTTOU".into(),
                23 => "SIGURG".into(),
                24 => "SIGXCPU".into(),
                25 => "SIGXFSZ".into(),
                26 => "SIGVTALRM".into(),
                27 => "SIGPROF".into(),
                29 => "SIGIO".into(),
                30 => "SIGPWR".into(),
                31 => "SIGSYS".into(),
                34 => "SIGRTMIN".into(),
                64 => "SIGRTMAX".into(),
                35..=63 => format!("SIGRTMIN+{}", n - 34),
                _ => signal_from_number(n).name(),
            };
            (n, name, describe(n).to_string())
        })
        .collect()
}

// ---- nice ----------------------------------------------------------------------------------------

pub fn io_class_from_index(i: i32) -> IoClass {
    match i {
        1 => IoClass::Idle,
        2 => IoClass::RealTime,
        _ => IoClass::BestEffort,
    }
}

// ---- affinity ------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct CpuChoice {
    pub index: u32,
    pub class: CoreClass,
    pub checked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AffinityPreset {
    All,
    Performance,
    Efficiency,
    None,
}

impl AffinityPreset {
    pub fn from_code(c: i32) -> AffinityPreset {
        match c {
            1 => AffinityPreset::Performance,
            2 => AffinityPreset::Efficiency,
            3 => AffinityPreset::None,
            _ => AffinityPreset::All,
        }
    }
}

/// Logical CPUs of the machine in index order, all selected.
pub fn cpu_choices(cpu: &Device) -> Vec<CpuChoice> {
    cpu.series
        .iter()
        .filter_map(|s| {
            let n = s.id.0.strip_prefix("util.cpu")?.parse::<u32>().ok()?;
            let class = match s.group {
                Some(Group::Core(c)) => c,
                _ => CoreClass::Unknown,
            };
            Some(CpuChoice { index: n, class, checked: true })
        })
        .collect()
}

pub fn has_classes(c: &[CpuChoice]) -> bool {
    c.iter().any(|x| x.class != CoreClass::Unknown)
}

pub fn apply_preset(c: &mut [CpuChoice], p: AffinityPreset) {
    for x in c.iter_mut() {
        x.checked = match p {
            AffinityPreset::All => true,
            AffinityPreset::Performance => x.class == CoreClass::Performance,
            AffinityPreset::Efficiency => x.class == CoreClass::Efficiency,
            AffinityPreset::None => false,
        };
    }
}

pub fn selected_count(c: &[CpuChoice]) -> usize {
    c.iter().filter(|x| x.checked).count()
}

/// `None` when nothing is selected (a process must keep at least one CPU).
pub fn to_cpuset(c: &[CpuChoice]) -> Option<CpuSet> {
    let v: Vec<u32> = c.iter().filter(|x| x.checked).map(|x| x.index).collect();
    (!v.is_empty()).then_some(CpuSet(v))
}

// ---- errors --------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct ErrorView {
    pub title: String,
    pub detail: String,
    pub hint: String,
    /// `(pid, text, failed)`: only for operations on several processes.
    pub rows: Vec<(String, String, bool)>,
    pub can_retry: bool,
    pub copy_text: String,
    /// Show each row as a name above its wrapped error instead of a one-line list.
    pub detailed: bool,
}

/// `what` = "send SIGKILL to", `target` = "firefox (PID 4242)", `args` = the syscall arguments.
pub fn error_view(what: &str, target: &str, args: &str, e: &ActionError) -> ErrorView {
    let detail = e.detail_line(args);
    let hint = e.hint.map(|h| h.text().to_string()).unwrap_or_default();
    let title = format!("Couldn't {what} {target}");
    let copy_text = if hint.is_empty() { format!("{title}\n{detail}") } else { format!("{title}\n{detail}\n{hint}") };
    ErrorView { title, detail, hint, rows: vec![], can_retry: e.helper_can_retry(), copy_text, detailed: false }
}

/// Result of signalling a whole tree: one row per process, failures first in the text.
pub fn tree_error_view(sig_name: &str, target: &str, results: &[(Pid, Result<(), ActionError>)]) -> Option<ErrorView> {
    let failed: Vec<&(Pid, Result<(), ActionError>)> = results.iter().filter(|(_, r)| r.is_err()).collect();
    if failed.is_empty() {
        return None;
    }
    let rows: Vec<(String, String, bool)> = results
        .iter()
        .map(|(pid, r)| match r {
            Ok(()) => (pid.to_string(), "OK".to_string(), false),
            Err(e) => (pid.to_string(), e.detail_line(&format!("{pid}, {sig_name}")), true),
        })
        .collect();
    let can_retry = failed.iter().any(|(_, r)| r.as_ref().err().is_some_and(|e| e.helper_can_retry()));
    let detail = format!("{} of {} processes could not be signalled.", failed.len(), results.len());
    let title = format!("Couldn't send {sig_name} to all of {target}");
    let copy_text = format!("{title}\n{detail}\n{}", rows.iter().map(|(p, t, _)| format!("{p}: {t}")).collect::<Vec<_>>().join("\n"));
    Some(ErrorView { title, detail, hint: String::new(), rows, can_retry, copy_text, detailed: false })
}

/// Several named items were changed at once and some of them failed. `what` = "stop", `noun` = "services".
pub fn batch_error_view(what: &str, noun: &str, attempted: usize, failures: &[(String, ActionError)]) -> ErrorView {
    let rows: Vec<(String, String, bool)> = failures
        .iter()
        .map(|(name, e)| (name.clone(), if e.errno.is_some() { e.detail_line("") } else { e.summary.clone() }, true))
        .collect();
    let title = format!("Couldn't {what} {} of {attempted} {noun}", failures.len());
    let detail = if failures.len() < attempted { format!("The other {} {} changed.", attempted - failures.len(), if attempted - failures.len() == 1 { "item was" } else { "items were" }) } else { String::new() };
    let hint = failures.iter().find_map(|(_, e)| e.hint.map(|h| h.text().to_string())).unwrap_or_default();
    let copy_text = format!("{title}\n{}", rows.iter().map(|(n, t, _)| format!("{n}: {t}")).collect::<Vec<_>>().join("\n"));
    ErrorView { title, detail, hint, rows, can_retry: false, copy_text, detailed: true }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btm_core::error::errno;
    use btm_core::model::*;

    #[test]
    fn signal_list_is_complete_and_named() {
        let s = all_signals();
        assert!(s.iter().any(|(n, name, _)| *n == 9 && name == "SIGKILL"));
        assert!(s.iter().any(|(n, name, _)| *n == 40 && name == "SIGRTMIN+6"));
        assert!(s.iter().all(|(_, name, _)| name.starts_with("SIG")));
        assert!(s.iter().all(|(n, _, _)| !matches!(n, 16 | 32 | 33)));
        assert_eq!(signal_from_number(15), Signal::Term);
        assert_eq!(signal_from_number(40), Signal::Other(40));
    }

    fn cpus() -> Vec<CpuChoice> {
        (0..4u32)
            .map(|i| CpuChoice { index: i, class: if i < 2 { CoreClass::Performance } else { CoreClass::Efficiency }, checked: true })
            .collect()
    }

    #[test]
    fn affinity_presets_and_zero_guard() {
        let mut c = cpus();
        apply_preset(&mut c, AffinityPreset::Performance);
        assert_eq!(to_cpuset(&c), Some(CpuSet(vec![0, 1])));
        apply_preset(&mut c, AffinityPreset::Efficiency);
        assert_eq!(selected_count(&c), 2);
        apply_preset(&mut c, AffinityPreset::None);
        assert_eq!(to_cpuset(&c), None);
        apply_preset(&mut c, AffinityPreset::All);
        assert_eq!(selected_count(&c), 4);
    }

    #[test]
    fn cpu_choices_from_device() {
        let d = Device {
            id: DeviceId::new("cpu"),
            kind: DeviceKind::Cpu,
            title: String::new(),
            subtitle: String::new(),
            sort_key: (0, false, 0),
            info: vec![],
            series: vec![
                SeriesDesc::new("util", "U", Unit::Percent, Scale::Auto),
                SeriesDesc::new("util.cpu0", "CPU 0", Unit::Percent, Scale::Auto).with_group(Group::Core(CoreClass::Performance)),
                SeriesDesc::new("util.cpu1", "CPU 1", Unit::Percent, Scale::Auto).with_group(Group::Core(CoreClass::Efficiency)),
            ],
        };
        let c = cpu_choices(&d);
        assert_eq!(c.len(), 2);
        assert!(has_classes(&c));
    }

    #[test]
    fn error_text() {
        let e = ActionError::new("kill", Some(errno::EPERM), Some(4242), "no");
        let v = error_view("send SIGKILL to", "firefox (PID 4242)", "4242, SIGKILL", &e);
        assert_eq!(v.title, "Couldn't send SIGKILL to firefox (PID 4242)");
        assert!(v.detail.starts_with("kill(4242, SIGKILL): EPERM"));
        assert!(v.can_retry && !v.hint.is_empty());
    }

    #[test]
    fn tree_errors_only_when_something_failed() {
        let ok: Vec<(Pid, Result<(), ActionError>)> = vec![(1, Ok(())), (2, Ok(()))];
        assert!(tree_error_view("SIGTERM", "x", &ok).is_none());
        let mixed = vec![(1, Ok(())), (3, Err(ActionError::new("kill", Some(errno::EPERM), Some(3), "no")))];
        let v = tree_error_view("SIGTERM", "x", &mixed).unwrap();
        assert_eq!(v.rows.len(), 2);
        assert!(v.rows[1].2 && !v.rows[0].2);
    }
}
