//! The app's state: the last snapshot, the histories behind the charts, and what the keys do.

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::Duration;

use anemo_core::history::Ring;
use anemo_core::sample::Snapshot;
use anemo_core::sensor::Group;
use anemo_core::system::Machine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::theme::Theme;

/// How far back the histories go.
pub const HISTORY_SPAN: Duration = Duration::from_secs(600);
/// The time windows the charts show, cycled with `w`.
pub const WINDOWS: [Duration; 3] = [Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(600)];

/// Whether the temperature chart draws a group: all but Other, whose keys mix unrelated parts.
pub fn charted(group: Group) -> bool {
    group != Group::Other
}

/// The pages, switched with Tab and Shift-Tab, or by number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    /// Fans and the charts.
    Overview,
    /// Every sensor.
    Sensors,
}

impl Page {
    pub const ALL: [Page; 2] = [Page::Overview, Page::Sensors];

    /// The page `by` places after this one, wrapping around.
    fn step(self, by: isize) -> Page {
        let i = Page::ALL.iter().position(|p| *p == self).unwrap_or(0) as isize;
        Page::ALL[(i + by).rem_euclid(Page::ALL.len() as isize) as usize]
    }
}

pub struct App {
    pub machine: Machine,
    pub interval: Duration,
    pub theme: Theme,
    snapshot: Option<Snapshot>,
    /// The hottest live sensor of each charted group, per sample.
    groups: BTreeMap<Group, Ring>,
    /// Each fan's actual speed, per sample.
    fans: Vec<Ring>,
    cap: usize,
    window: usize,
    pub page: Page,
    /// The first line of the sensor list on screen.
    pub scroll: u16,
    /// The last line the sensor list can scroll to, as the last frame drew it.
    scroll_max: Cell<u16>,
    pub help: bool,
    pub quit: bool,
}

impl App {
    pub fn new(machine: Machine, interval: Duration, theme: Theme) -> App {
        let cap = (HISTORY_SPAN.as_secs_f64() / interval.as_secs_f64()).ceil().max(1.0) as usize;
        App {
            machine,
            interval,
            theme,
            snapshot: None,
            groups: BTreeMap::new(),
            fans: Vec::new(),
            cap,
            window: 1,
            page: Page::Overview,
            scroll: 0,
            scroll_max: Cell::new(0),
            help: false,
            quit: false,
        }
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    /// Takes a snapshot, after `missed` samples that never came (the Mac slept, the sampler fell
    /// behind): those stay in the histories as gaps, so the charts keep real time.
    pub fn on_snapshot(&mut self, snapshot: Snapshot, missed: usize) {
        let gaps = missed.min(self.cap);
        for group in snapshot.groups().into_iter().filter(|g| charted(*g)) {
            let ring = self.groups.entry(group).or_insert_with(|| Ring::new(self.cap));
            for _ in 0..gaps {
                ring.push(None);
            }
            ring.push(snapshot.summary(group).max);
        }
        for fan in &snapshot.fans {
            let i = usize::from(fan.index);
            while self.fans.len() <= i {
                self.fans.push(Ring::new(self.cap));
            }
            for _ in 0..gaps {
                self.fans[i].push(None);
            }
            self.fans[i].push(fan.actual);
        }
        self.snapshot = Some(snapshot);
    }

    pub fn group_history(&self, group: Group) -> Option<&Ring> {
        self.groups.get(&group)
    }

    pub fn fan_history(&self, index: usize) -> Option<&Ring> {
        self.fans.get(index)
    }

    /// How far back the charts reach.
    pub fn window(&self) -> Duration {
        WINDOWS[self.window]
    }

    /// Called by the sensor list as it draws: the last line it can start at.
    pub fn set_scroll_max(&self, max: u16) {
        self.scroll_max.set(max);
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if self.help {
            match key.code {
                KeyCode::Char('q') => self.quit = true,
                KeyCode::Esc | KeyCode::Char('?') => self.help = false,
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('w') => self.window = (self.window + 1) % WINDOWS.len(),
            KeyCode::Tab => self.page = self.page.step(1),
            KeyCode::BackTab => self.page = self.page.step(-1),
            KeyCode::Char('1') => self.page = Page::Overview,
            KeyCode::Char('2') => self.page = Page::Sensors,
            _ if self.page == Page::Sensors => self.scroll_sensors(key.code, ctrl),
            _ => {}
        }
    }

    /// The sensor page's keys: they move the list, from where it shows (the list may have grown
    /// shorter since the last key).
    fn scroll_sensors(&mut self, code: KeyCode, ctrl: bool) {
        let max = self.scroll_max.get();
        let at = self.scroll.min(max);
        self.scroll = match code {
            KeyCode::Char('j') | KeyCode::Down => at.saturating_add(1).min(max),
            KeyCode::Char('k') | KeyCode::Up => at.saturating_sub(1),
            KeyCode::Char('d') if ctrl => at.saturating_add(10).min(max),
            KeyCode::Char('u') if ctrl => at.saturating_sub(10),
            KeyCode::PageDown => at.saturating_add(10).min(max),
            KeyCode::PageUp => at.saturating_sub(10),
            KeyCode::Char('g') | KeyCode::Home => 0,
            KeyCode::Char('G') | KeyCode::End => max,
            _ => return,
        };
    }
}
