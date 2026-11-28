//! Visible tabs and selection logic (hides tabs without a provider).
use btm_core::demand::Tab;

#[derive(Clone, Debug)]
pub struct TabModel {
    available: Vec<Tab>,
    tabs: Vec<Tab>,
    current: usize,
}

impl TabModel {
    /// `default_tab` falls back to the first tab when it is not visible.
    pub fn new(has_services: bool, has_journal: bool, has_containers: bool, has_cron: bool, default_tab: Tab) -> Self {
        let tabs: Vec<Tab> = Tab::ALL
            .into_iter()
            .filter(|t| (has_services || *t != Tab::Services) && (has_journal || *t != Tab::Systemd) && (has_containers || *t != Tab::Containers) && (has_cron || *t != Tab::Crontab))
            .collect();
        let current = tabs.iter().position(|t| *t == default_tab).unwrap_or(0);
        TabModel { available: tabs.clone(), tabs, current }
    }
    pub fn available(&self) -> &[Tab] {
        &self.available
    }
    pub fn apply_visibility(&mut self, hidden: &[Tab]) -> bool {
        let previous = self.current();
        self.tabs = self.available.iter().copied().filter(|t| !t.can_hide() || !hidden.contains(t)).collect();
        self.current = self.tabs.iter().position(|t| *t == previous).unwrap_or(0);
        self.current() != previous
    }
    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }
    pub fn labels(&self) -> Vec<&'static str> {
        self.tabs.iter().map(|t| t.label()).collect()
    }
    pub fn current(&self) -> Tab {
        self.tabs[self.current]
    }
    pub fn current_index(&self) -> usize {
        self.current
    }
    /// Returns true when the selection changed. Out-of-range indices (Ctrl+4 without Services) are ignored.
    pub fn select_index(&mut self, i: usize) -> bool {
        if i < self.tabs.len() && i != self.current {
            self.current = i;
            true
        } else {
            false
        }
    }
    /// Position named by a number key's text (`1` or, with Shift held, `!` on a US layout), 0-based.
    pub fn index_for_key(text: &str) -> Option<usize> {
        const SHIFTED: &str = "!@#$%^&*(";
        let mut chars = text.chars();
        let c = chars.next()?;
        if chars.next().is_some() {
            return None;
        }
        match c.to_digit(10) {
            Some(d) if d >= 1 => Some(d as usize - 1),
            _ => SHIFTED.chars().position(|s| s == c),
        }
    }
    pub fn cycle(&mut self, delta: i32) -> bool {
        let n = self.tabs.len() as i32;
        let next = (self.current as i32 + delta).rem_euclid(n) as usize;
        self.select_index(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_hidden_without_provider() {
        let m = TabModel::new(false, false, false, false, Tab::Processes);
        assert_eq!(m.labels(), ["Processes", "Performance", "Users", "Startup", "Ports", "Sysinfo", "Disk scanner"]);
        assert!(!m.tabs().contains(&Tab::Services));
        let m = TabModel::new(true, false, false, false, Tab::Processes);
        assert_eq!(m.labels().len(), 8);
        assert!(!m.tabs().contains(&Tab::Systemd));
        let m = TabModel::new(false, true, false, false, Tab::Systemd);
        assert_eq!(m.current(), Tab::Systemd);
        assert_eq!(&m.tabs()[m.current_index()..], [Tab::Systemd, Tab::DiskScanner]);
    }

    #[test]
    fn containers_are_between_systemd_and_disk_scanner_when_available() {
        let m = TabModel::new(true, true, true, false, Tab::Containers);
        assert_eq!(m.current(), Tab::Containers);
        assert_eq!(&m.tabs()[m.current_index() - 1..], [Tab::Systemd, Tab::Containers, Tab::DiskScanner]);
    }

    #[test]
    fn crontab_is_last_and_only_with_a_provider() {
        let m = TabModel::new(true, true, true, true, Tab::Crontab);
        assert_eq!(m.current(), Tab::Crontab);
        assert_eq!(m.tabs().last(), Some(&Tab::Crontab));
        assert!(!TabModel::new(true, true, true, false, Tab::Processes).tabs().contains(&Tab::Crontab));
    }

    #[test]
    fn default_tab_and_fallback() {
        assert_eq!(TabModel::new(true, false, false, false, Tab::Startup).current(), Tab::Startup);
        // default tab is Services but it is hidden -> first tab
        assert_eq!(TabModel::new(false, false, false, false, Tab::Services).current(), Tab::Processes);
    }

    #[test]
    fn cycling_wraps_both_ways() {
        let mut m = TabModel::new(true, false, false, false, Tab::Processes);
        assert!(m.cycle(-1));
        assert_eq!(m.current(), Tab::DiskScanner);
        assert!(m.cycle(1));
        assert_eq!(m.current(), Tab::Processes);
    }

    #[test]
    fn number_keys_map_to_positions() {
        assert_eq!(TabModel::index_for_key("1"), Some(0));
        assert_eq!(TabModel::index_for_key("!"), Some(0));
        assert_eq!(TabModel::index_for_key("3"), Some(2));
        assert_eq!(TabModel::index_for_key("#"), Some(2));
        assert_eq!(TabModel::index_for_key("0"), None);
        assert_eq!(TabModel::index_for_key("a"), None);
    }

    #[test]
    fn hidden_tabs_do_not_take_shortcut_slots() {
        let mut m = TabModel::new(false, true, false, false, Tab::Ports);
        assert!(!m.apply_visibility(&[Tab::Users, Tab::Startup]));
        assert_eq!(m.current_index(), TabModel::index_for_key("#").unwrap());
        assert!(m.apply_visibility(&[Tab::Users, Tab::Startup, Tab::Ports]));
        assert_eq!(m.current(), Tab::Processes);
        assert!(m.select_index(TabModel::index_for_key("#").unwrap()));
        assert_eq!(m.current(), Tab::Sysinfo);
        assert!(!m.apply_visibility(&[]));
        assert!(!m.tabs().contains(&Tab::Services));
        assert!(m.tabs().contains(&Tab::Ports));
    }

    #[test]
    fn ctrl_digit_out_of_range_ignored() {
        let mut m = TabModel::new(false, false, false, false, Tab::Processes);
        assert!(!m.select_index(7));
        assert!(m.select_index(2));
        assert!(!m.select_index(2));
    }
}
