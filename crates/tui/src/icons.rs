//! Nerd Font icons beside the page names, panel titles, sensor groups, fan states and a few
//! notices, or none (`--no-icons`, for a terminal whose font has no Nerd Font glyphs). Each icon
//! comes with the space after it: these glyphs can run wider than their cell.

#[cfg(test)]
mod tests;

use anemo_core::sensor::Group;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Icons {
    on: bool,
}

impl Icons {
    /// Material Design icons from the Nerd Fonts set (`nf-md-*`).
    pub const NERD: Icons = Icons { on: true };
    /// No icons: every one is empty.
    pub const NONE: Icons = Icons { on: false };

    fn pick(self, icon: &'static str) -> &'static str {
        if self.on { icon } else { "" }
    }

    /// nf-md-view_dashboard
    pub fn overview(self) -> &'static str {
        self.pick("\u{F056E} ")
    }

    /// nf-md-thermometer
    pub fn sensors(self) -> &'static str {
        self.pick("\u{F050F} ")
    }

    /// nf-md-chart_bell_curve
    pub fn curve(self) -> &'static str {
        self.pick("\u{F0C50} ")
    }

    /// nf-md-fan
    pub fn fans(self) -> &'static str {
        self.pick("\u{F0210} ")
    }

    /// nf-md-chart_line_variant
    pub fn fan_chart(self) -> &'static str {
        self.pick("\u{F07B1} ")
    }

    /// nf-md-thermometer_chevron_up
    pub fn hottest(self) -> &'static str {
        self.pick("\u{F0E03} ")
    }

    /// nf-md-apple
    pub fn machine(self) -> &'static str {
        self.pick("\u{F0035} ")
    }

    /// nf-md-keyboard
    pub fn keys(self) -> &'static str {
        self.pick("\u{F030C} ")
    }

    /// nf-md-fan_auto: the system runs the fan.
    pub fn auto(self) -> &'static str {
        self.pick("\u{F171D} ")
    }

    /// nf-md-lock: anemo holds the fan.
    pub fn held(self) -> &'static str {
        self.pick("\u{F033E} ")
    }

    /// nf-md-timer_sand: anemo is taking the fan.
    pub fn taking(self) -> &'static str {
        self.pick("\u{F051F} ")
    }

    /// nf-md-alert: a fan or the unlock did not go back.
    pub fn alert(self) -> &'static str {
        self.pick("\u{F0026} ")
    }

    /// nf-md-fire: the guard holds the fans at their maximum.
    pub fn hot(self) -> &'static str {
        self.pick("\u{F0238} ")
    }

    /// nf-md-mouse
    pub fn mouse(self) -> &'static str {
        self.pick("\u{F037D} ")
    }

    /// nf-md-lock_outline: anemo only reads.
    pub fn read_only(self) -> &'static str {
        self.pick("\u{F0341} ")
    }

    /// The icon of a group of sensors.
    pub fn group(self, group: Group) -> &'static str {
        self.pick(match group {
            // nf-md-cpu_64_bit, nf-md-chip
            Group::CpuPerformance => "\u{F0EE0} ",
            Group::CpuEfficiency => "\u{F061A} ",
            // nf-md-expansion_card
            Group::Gpu => "\u{F08AE} ",
            // nf-md-harddisk
            Group::Storage => "\u{F02CA} ",
            // nf-md-battery
            Group::Battery => "\u{F0079} ",
            // nf-md-thermometer_lines
            Group::Other => "\u{F0510} ",
        })
    }
}
