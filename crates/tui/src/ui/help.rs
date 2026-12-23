//! The help popup: the keys, and what a `~` means.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use anemo_core::control::GUARD_CELSIUS;
use anemo_core::sample::STALE_AFTER;

use super::{panel, says};
use crate::app::{App, WINDOWS};
use crate::daemon::install::INSTALL;
use crate::format;

/// Draws the help over `area`, and says where it lies.
pub fn render(frame: &mut Frame, area: Rect, app: &App) -> Rect {
    let theme = &app.theme;
    let windows = WINDOWS.map(format::span).join(", ");
    let keys: [(&str, String); 17] = [
        ("q  Esc", "quit".into()),
        ("?", "this help".into()),
        ("Tab  1 2 3", "page: overview, sensors, curve".into()),
        ("w", format!("chart window: {windows}")),
        ("j k  ↓ ↑", "overview: pick a fan, or All below them".into()),
        ("space", "overview: Mac, Fixed or Curve, in turn".into()),
        ("+ -  PgUp PgDn", "overview: Fixed, ±100, ±500 rpm".into()),
        ("x  a  A", "overview: max, Mac, every fan Mac".into()),
        ("m", "mouse on/off (off: select text)".into()),
        ("c  3", "the selected fan's curve".into()),
        ("h l H L j k", "curve: pick and move a point".into()),
        ("n d p", "curve: add, delete, preset".into()),
        ("Enter  a", "curve: follow it, back to Mac".into()),
        ("[ ]", "curve: the other fan".into()),
        ("j k  ↓ ↑", "sensors: scroll".into()),
        ("^d ^u  PgDn PgUp", "sensors: scroll by ten lines".into()),
        ("g G  Home End", "sensors: first, last".into()),
    ];
    let mut lines: Vec<Line> = keys
        .into_iter()
        .map(|(keys, what)| {
            Line::from(vec![Span::styled(format!("{keys:>17}  "), theme.heading()), Span::styled(what, theme.text())])
        })
        .collect();
    lines.push(Line::raw(""));
    lines.push(Line::styled(stale_note(), theme.dim()));
    let state = app.remote.as_ref().and_then(|remote| remote.state());
    if state.is_some() {
        lines.push(Line::styled(STAYS_NOTE, theme.dim()));
        lines.push(Line::styled(fixed_note(), theme.dim()));
    } else {
        lines.push(Line::styled(if app.daemon { DAEMON_NOTE } else { RESTORE_NOTE }, theme.dim()));
    }
    if state.is_none() && app.remote.is_some() && app.can_install && app.read_only().is_some_and(says::installs) {
        lines.push(Line::styled(INSTALL_NOTE, theme.dim()));
    }
    if let Some(version) = app.remote.as_ref().and_then(|remote| remote.other_version()) {
        let differ = format!(" the daemon is anemo {version}, this is {}", env!("CARGO_PKG_VERSION"));
        lines.push(Line::styled(differ, theme.manual()));
        lines.push(Line::styled(format!(" to have it run this one: {INSTALL}"), theme.manual()));
    }
    let (width, all) = (60, lines.len() as u16 + 2);
    let height = all.min(area.height);
    app.set_help_scroll_max(all - height);
    if area.width < width || height < LEAST_ROWS {
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(BRIEF).style(theme.text()).wrap(Wrap { trim: true }), area);
        return area;
    }
    let popup = Rect { x: area.x + (area.width - width) / 2, y: area.y + (area.height - height) / 2, width, height };
    frame.render_widget(Clear, popup);
    let more = if height < all { " · j/k scroll" } else { "" };
    let block = panel(theme, format!("{}Keys{more}", app.icons.keys()));
    let list = Paragraph::new(lines).block(block).scroll((app.help_scroll.min(all - height), 0));
    frame.render_widget(list, popup);
    popup
}

/// The fewest rows the list scrolls in, with its border.
const LEAST_ROWS: u16 = 5;

/// The keys, for a pane that has no room for the list, the way back first.
const BRIEF: &str = "? back · q quit · 1 2 3 pages · j k fan · space Mac Fixed Curve · + - rpm · x max · a Mac · \
                     A all Mac · c curve · w graph";

/// What to do when anemo could not hand a fan back.
pub(crate) const RESTORE_NOTE: &str = " killed while holding a fan? anemo --restore";
/// The same, where the daemon does it.
pub(crate) const DAEMON_NOTE: &str = " a killed anemo's fan? the anemo daemon hands it back";

/// What is set by hand stays, where the daemon has the fans.
const STAYS_NOTE: &str = " what is set stays with no window open and after a restart";
/// How to come by control where no daemon answers.
const INSTALL_NOTE: &str = " a key for a fan offers to install the daemon";

/// What Fixed means where nobody may look, and its sign in a small pane.
fn fixed_note() -> String {
    format!(" Fixed (F in a small pane): no faster with heat until {GUARD_CELSIUS:.0}°")
}

/// What a `~` after a value means.
pub(crate) fn stale_note() -> String {
    format!(" 71.6~  held for {}: left out of the figures", format::span(STALE_AFTER))
}
