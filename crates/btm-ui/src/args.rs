//! Command-line arguments.
use btm_platform::PlatformChoice;
use clap::Parser;
use std::num::NonZeroUsize;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "bowsers_task_manager", version, args_override_self = true)]
pub struct Args {
    #[arg(long)]
    fake: bool,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Replay process and performance data captured with --record for debugging.
    #[arg(long, value_name = "FILE")]
    replay: Option<PathBuf>,
    /// Save settings to this location instead.
    #[arg(long = "store", value_name = "PATH")]
    pub store_path: Option<PathBuf>,
    /// Keep settings in memory only (nothing is read or written).
    #[arg(long)]
    pub no_store: bool,
    #[arg(long)]
    pub gallery: bool,
    #[arg(long, hide = true)]
    pub pick_folder: bool,
    /// Override the detected service manager.
    #[arg(long, value_name = "ID")]
    pub service_backend: Option<String>,
    #[arg(long, overrides_with = "light")]
    dark: bool,
    #[arg(long)]
    light: bool,
    /// Make the fake process controller fail (eperm, esrch, einval, or partial).
    #[arg(long, value_name = "MODE")]
    pub fake_fail: Option<String>,
    /// Do not use.
    #[arg(long)]
    pub debug: bool,
    /// Set the number of logical processors on the fake machine.
    #[arg(long, value_name = "N")]
    cpus: Option<NonZeroUsize>,
}

impl Args {
    pub fn choice(&self) -> PlatformChoice {
        if self.fake {
            PlatformChoice::Fake { seed: self.seed, cpus: self.cpus() }
        } else if let Some(path) = &self.replay {
            PlatformChoice::Replay(path.clone())
        } else {
            PlatformChoice::Auto
        }
    }

    pub fn cpus(&self) -> Option<usize> {
        self.cpus.map(NonZeroUsize::get)
    }

    pub fn gallery_theme(&self) -> Option<i32> {
        match (self.dark, self.light) {
            (true, _) => Some(2),
            (_, true) => Some(1),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Result<Args, clap::Error> {
        Args::try_parse_from(std::iter::once("bowsers_task_manager").chain(v.iter().copied()))
    }

    #[test]
    fn defaults_and_flags() {
        assert_eq!(p(&[]).unwrap().choice(), PlatformChoice::Auto);
        assert_eq!(p(&["--fake"]).unwrap().choice(), PlatformChoice::Fake { seed: 1, cpus: None });
        assert_eq!(p(&["--fake", "--seed", "9"]).unwrap().choice(), PlatformChoice::Fake { seed: 9, cpus: None });
        assert_eq!(p(&["--seed", "9", "--fake"]).unwrap().choice(), PlatformChoice::Fake { seed: 9, cpus: None });
        assert!(p(&["--no-store"]).unwrap().no_store);
        assert_eq!(p(&["--fake", "--fake-fail", "eperm"]).unwrap().fake_fail.as_deref(), Some("eperm"));
        assert_eq!(p(&["--gallery", "--dark"]).unwrap().gallery_theme(), Some(2));
        assert_eq!(p(&["--gallery", "--dark", "--light"]).unwrap().gallery_theme(), Some(1));
        assert_eq!(p(&["--fake", "--cpus", "8"]).unwrap().choice(), PlatformChoice::Fake { seed: 1, cpus: Some(8) });
        assert_eq!(p(&["--store", "/tmp/x"]).unwrap().store_path, Some("/tmp/x".into()));
    }

    #[test]
    fn errors() {
        assert!(p(&["--bogus"]).is_err());
        assert!(p(&["--seed"]).is_err());
        assert!(p(&["--seed", "x"]).is_err());
        assert!(p(&["--replay"]).is_err());
        assert!(p(&["--cpus", "0"]).is_err());
    }
}
