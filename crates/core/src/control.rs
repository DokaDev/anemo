//! Fan control: holding a fan at a target speed, and handing it back to the system.
//!
//! A fan is held by writing its mode, `F{n}Md=1`, then its target, `F{n}Tg`. Where the firmware
//! holds the fans itself (mode 3, on some chips), the mode write is refused until `Ftst=1`
//! unlocks it, which can take seconds: the fan is then *taking*, and [`Controller::step`]
//! retries every [`RETRY_EVERY`] for up to [`UNLOCK_TIMEOUT`]. For some seconds after a hand-back
//! the mode write is refused the same way while the mode reads 0, until the system has the fan
//! again: that is waited for first, up to [`RECLAIM_TIMEOUT`]. Handing back writes the mode to 0
//! and, once no fan is held, `Ftst=0` if anemo set it; both are read back. Writes need root.
//!
//! A fan is anemo's ([`FanControl::owned`]) from just before its mode is written until it reads
//! automatic again: a hand-back that fails leaves it [`FanControl::NotBack`], still owned, set to
//! its maximum (fast, not slow, if it stays manual) and retried, never forgotten. Only the last
//! hand-back, when anemo ends, waits for a key to come back; the others try once per
//! [`NOT_BACK_RETRY`], so a stuck key never stalls sampling or the guard.
//!
//! The SMC enforces nothing, so the controller does:
//! - targets are clamped to the fan's own minimum and maximum (never below, never 0);
//! - a fan whose mode reads manual when anemo did not set it belongs to someone else: not taken;
//! - when the hottest CPU or GPU sensor, smoothed over a few seconds, reaches [`GUARD_CELSIUS`],
//!   or a single reading reaches [`GUARD_SPIKE_CELSIUS`], or none can be read (nor when none
//!   of the CPU's does, whatever the GPU's say: [`Snapshot::hottest`]), every fan anemo
//!   owns goes to its maximum and stays there until the user lowers it after it cools (with
//!   [`BlindPolicy::Release`], when none can be read it goes back to the system instead);
//! - where no one may be there to lower it ([`Controller::unattended`]), a fan held at a speed goes
//!   back to that speed by itself then, slowly. When the guard acted [`GUARD_REPEATS`] times within
//!   [`GUARD_REPEATS_WITHIN`], that speed is too low for what the Mac does: the fan stays at its
//!   maximum until it was below [`COOL_CELSIUS`] for [`COOL_FOR`] since the guard last acted;
//! - while `Ftst` is set the system runs no fan, and the firmware keeps one nobody holds at its
//!   minimum. So the fans are held all or none then: with one that was asked for, the others go
//!   along on their own curves ([`ControlStatus::along`]), but for another program's, and they go
//!   back with the last one that was asked for;
//! - the unlock is written only when the fan's mode reads 3, the firmware holding it; any other
//!   refusal is not answered with a write to `Ftst`;
//! - a fan another program takes while anemo waits for it is left to that one, with no write;
//! - while no CPU or GPU sensor reads, no fan is newly taken: nothing could guard it;
//! - a mode key must be a one-byte `ui8 ` and a target a four-byte `flt `, else the fan is left
//!   alone.
//! - a held fan the system took back (after sleep, say) is taken again after [`RETAKE_EVERY`],
//!   a few times at most. So is one whose target reads below its minimum, which anemo never writes:
//!   it rests though its mode still reads manual. And the guard goes by the target that reads, not
//!   by the one it wrote.
//! - a fan that was asked for and could not be held is asked for once more after the Mac woke for
//!   its user ([`Controller::again`]): in a dark wake the firmware does not let go of it.
//!
//! A fan can also follow a [`Curve`]: each sample, the hottest CPU or GPU sensor, smoothed over a
//! few seconds (`curve::smoothed`, since that maximum jumps by degrees from second to second),
//! sets its target on the curve. It speeds up with it and slows down by at most
//! [`CURVE_EASE_RPM_PER_S`], so the fan does not hunt; changes under [`CURVE_MIN_CHANGE`] are not
//! written. The guard comes first.
//!
//! The controller lives on the thread that samples, so SMC calls never interleave.

#[cfg(test)]
mod tests;

use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::curve::{self, Curve, Preset};
use crate::fan::{FTST, FanMode};
use crate::sample::Snapshot;
use crate::smc::{Key, KeyInfo, SmcError, SmcIo};
use crate::value;

/// How often a mode write is retried while the firmware has not let go.
pub const RETRY_EVERY: Duration = Duration::from_millis(100);
/// How long to wait for the firmware to let go, once unlocked, before giving up.
pub const UNLOCK_TIMEOUT: Duration = Duration::from_secs(15);
/// How long to wait for the system to have a fan again that was handed back just before, by this
/// anemo or another: until then it refuses it as if it held it, and there is nothing to unlock.
pub const RECLAIM_TIMEOUT: Duration = Duration::from_secs(10);
/// How long after an unlock was written back the system may take to have its fans again (3 s on an
/// M3 Pro). It takes back one that is held before that too, so none is taken meanwhile while its
/// mode reads 0: at 3 the system has it, and it is unlocked at once.
pub const RECLAIM_WITHIN: Duration = Duration::from_secs(4);
/// How long after it was last taken a held fan that the system took back is taken again.
pub const RETAKE_EVERY: Duration = Duration::from_secs(5);
/// How many retakes within [`RETAKE_WINDOW`] before anemo lets the system have the fan.
pub const MAX_RETAKES: usize = 3;
pub const RETAKE_WINDOW: Duration = Duration::from_secs(120);
/// How long after the Mac woke for its user a fan it was not given in its sleep is asked for again.
pub const AGAIN_AFTER: Duration = Duration::from_secs(30);
/// How long before a fan that could not be taken along with another is tried again; twice that each
/// time after, up to [`ALONG_LONGEST`]. When it is hot the guard does not wait for that.
pub const ALONG_AGAIN: Duration = Duration::from_secs(60);
pub const ALONG_LONGEST: Duration = Duration::from_secs(30 * 60);
/// How long a fan must be held before that wait starts from [`ALONG_AGAIN`] again.
const ALONG_STEADY: Duration = Duration::from_secs(30 * 60);
/// How often a fan that did not go back is tried again.
pub const NOT_BACK_RETRY: Duration = Duration::from_secs(1);
/// After anemo hands a fan (or `Ftst`) back, how long it makes sure it stays back, reading it
/// every [`RETRY_EVERY`]: the SMC can apply a write a moment after a read already showed the
/// value before it.
pub const RECHECK_FOR: Duration = Duration::from_secs(5);
/// As anemo ends, how long it watches what it handed back in the last [`RECHECK_FOR`].
pub const EXIT_WATCH: Duration = Duration::from_millis(500);
/// The smoothed hottest CPU or GPU sensor at or above this sends every held fan to its maximum.
pub const GUARD_CELSIUS: f64 = 95.0;
/// A single reading at or above this does it at once.
pub const GUARD_SPIKE_CELSIUS: f64 = 100.0;
/// How far below [`GUARD_CELSIUS`] the smoothed hottest sensor must fall before the guard lets go.
pub const GUARD_HYSTERESIS: f64 = 5.0;
/// How many times the guard acts within [`GUARD_REPEATS_WITHIN`] before an unattended fan held at a
/// speed no longer goes back to it, but stays at its maximum ([`Controller::unattended`]).
pub const GUARD_REPEATS: usize = 3;
pub const GUARD_REPEATS_WITHIN: Duration = Duration::from_secs(30 * 60);
/// It does until the smoothed hottest sensor was below this for [`COOL_FOR`] in all since the guard
/// last acted.
pub const COOL_CELSIUS: f64 = 75.0;
pub const COOL_FOR: Duration = Duration::from_secs(5 * 60);
/// The most that counts between two samples: with a longer gap (a sleep, a thread that hung) nobody
/// knows how hot it was.
const COOL_STEP: Duration = Duration::from_secs(2);
/// How often the guard must look while anemo holds a fan, whatever the sampling interval.
pub const GUARD_EVERY: Duration = Duration::from_secs(1);
/// Samples in a row with no CPU or GPU temperature before the guard acts ([`BlindPolicy`]).
const BLIND_SAMPLES: u32 = 2;
/// And how long since the first of them: at a short interval two samples are but a blink. Less
/// than [`GUARD_EVERY`], so there the second sample still is enough, a little early too.
const BLIND_FOR: Duration = Duration::from_millis(750);
/// How fast a fan on a curve may slow down, and an unattended one after the guard, rpm per second.
pub const CURVE_EASE_RPM_PER_S: f64 = 50.0;
/// A curve's target is written only when it moves at least this much, rpm.
pub const CURVE_MIN_CHANGE: f64 = 25.0;
/// A fan range beyond this is a misread.
const MAX_PLAUSIBLE_RPM: f64 = 20_000.0;

/// What anemo does with a fan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FanControl {
    /// The system drives it.
    System,
    /// Waiting for the firmware to let go of it, to hold it at `target` rpm.
    Taking { target: f64 },
    /// Held at `target` rpm.
    Held { target: f64 },
    /// Following its curve, at `target` rpm now.
    Following { target: f64 },
    /// anemo wrote its mode and could not write it back: it keeps trying.
    NotBack,
    /// Taking or holding it failed; the system drives it.
    Failed(ControlError),
}

impl FanControl {
    /// The target anemo holds or is taking the fan to.
    pub fn target(self) -> Option<f64> {
        match self {
            FanControl::Taking { target } | FanControl::Held { target } | FanControl::Following { target } => {
                Some(target)
            }
            _ => None,
        }
    }

    /// anemo has written this fan's mode and must hand it back.
    pub fn owned(self) -> bool {
        matches!(
            self,
            FanControl::Taking { .. } | FanControl::Held { .. } | FanControl::Following { .. } | FanControl::NotBack
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlError {
    /// Writes need root.
    NotPermitted,
    /// Another program holds the fan: its mode reads manual and anemo did not set it.
    Busy,
    /// The firmware did not let go within [`UNLOCK_TIMEOUT`].
    Timeout,
    /// The system took the fan back more than [`MAX_RETAKES`] times.
    TakenBack,
    /// No CPU or GPU sensor could be read: the fan was not taken, or [`BlindPolicy::Release`]
    /// handed it back.
    Blind,
    /// The SMC refused a write.
    Refused(SmcError),
}

impl From<SmcError> for ControlError {
    fn from(e: SmcError) -> ControlError {
        if e.is_not_permitted() { ControlError::NotPermitted } else { ControlError::Refused(e) }
    }
}

/// What the guard does with the fans anemo owns when no CPU or GPU sensor can be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlindPolicy {
    /// Sends them to their maximum, as if it were hot: someone is there to lower them.
    #[default]
    Max,
    /// Hands them back to the system: no one may be there.
    Release,
}

/// Why the guard acts: it holds every fan at its maximum, or has just handed them back
/// ([`BlindPolicy::Release`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Guard {
    /// A CPU or GPU sensor reached [`GUARD_CELSIUS`]; this is the hottest it read.
    Hot(f64),
    /// No CPU or GPU sensor could be read.
    Blind,
}

/// What the UI asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Hold fan `fan` at `rpm` (clamped to its range).
    Hold { fan: u8, rpm: f64 },
    /// Hold every fan anemo can control at one speed, `rpm` within the range they share: from
    /// the highest minimum to the lowest maximum, so together no fan goes past the slowest
    /// one's maximum.
    HoldAll { rpm: f64 },
    /// Hold the fans together `by` rpm faster (or slower) than they are held together, else than
    /// the average of what they are held at or turn at, in whole hundreds; within the range
    /// they share.
    StepAll { by: f64 },
    /// Hold fan `fan` `by` rpm faster (or slower) than anemo holds it, else than it turns, in
    /// whole hundreds.
    Step { fan: u8, by: f64 },
    /// Have fan `fan` follow `curve` (from now on, when it already follows one).
    Follow { fan: u8, curve: Curve },
    /// Hold each fan where it is: at anemo's target, else its speed in whole hundreds.
    FixAll,
    /// Have each fan listed follow its curve: the fans together.
    FollowAll { curves: Vec<(u8, Curve)> },
    /// What curve fan `fan` is to follow when it goes along with another. It takes no fan.
    Curve { fan: u8, curve: Curve },
    /// Hand fan `fan` back to the system. While the system runs none, because of another that was
    /// asked for, it goes along with that one instead.
    Release { fan: u8 },
    /// Hand every fan back to the system.
    ReleaseAll,
}

/// The state of control, for the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlStatus {
    /// Each controllable fan by index.
    pub fans: Vec<(u8, FanControl)>,
    /// Why every held fan is at its maximum, or was just handed back, while the guard acts.
    pub guard: Option<Guard>,
    /// anemo set `Ftst` and could not write it back yet: it keeps trying.
    pub unlock_not_back: bool,
    /// The fans nobody asked for, which anemo holds because the system runs none while it holds
    /// another: each with that one.
    pub along: Vec<(u8, u8)>,
    /// `Ftst` is set, by anemo or another program, and not on its way back: the system runs no fan,
    /// and one that nobody holds stays at its minimum.
    pub unlocked: bool,
    /// When the Mac last woke for its user, unless it slept since.
    pub awake: Option<Instant>,
    /// The speed each fan held at one was asked for, when unattended ([`Controller::unattended`]):
    /// its target is above that while the guard acts, and for a while after.
    pub fixed: Vec<(u8, f64)>,
    /// The guard acted too often: the fans in `fixed` stay at their maximum until it was cool for
    /// long ([`GUARD_REPEATS`], [`COOL_FOR`]).
    pub kept_at_max: bool,
}

impl ControlStatus {
    pub fn fan(&self, index: u8) -> Option<FanControl> {
        self.fans.iter().find(|(i, _)| *i == index).map(|(_, c)| *c)
    }

    /// The speed the fan of this index was asked for, wherever its target is now.
    pub fn fixed(&self, index: u8) -> Option<f64> {
        self.fixed.iter().find(|(i, _)| *i == index).map(|(_, rpm)| *rpm)
    }

    /// The fan that the one of this index goes along with, when it does.
    pub fn with(&self, index: u8) -> Option<u8> {
        self.along.iter().find(|(i, _)| *i == index).map(|(_, other)| *other)
    }
}

type Field = (Key, KeyInfo);

struct Slot {
    index: u8,
    mode: Field,
    target: Field,
    min: f64,
    max: f64,
    state: FanControl,
    /// It was asked for, the last time anemo took it: what counts is [`Slot::asked_for`].
    chosen: bool,
    /// The speed it turned at in the last sample.
    actual: Option<f64>,
    /// The target it read in the last sample, unless anemo has written one since.
    reads: Option<f64>,
    /// When the mode was last written or retried.
    last_try: Instant,
    /// When taking began, or the unlock for it, for the timeouts.
    taking_since: Instant,
    /// The firmware was seen to hold it since taking began, so it is being unlocked.
    unlocking: bool,
    /// When the system's takings back were answered, for the cap.
    retakes: Vec<Instant>,
    /// The curve it follows, when it does.
    curve: Option<Curve>,
    /// The speed it was asked for, when it follows no curve and the controller is unattended.
    fixed: Option<f64>,
    /// The curve it is to follow when it goes along with another.
    own: Curve,
    /// How long after it failed it is tried again, when it is to go along with another.
    along_wait: Duration,
    /// When its curve target was last worked out, or that of its way back to `fixed`, for easing
    /// down.
    curve_at: Instant,
    /// The eased target, unrounded: easing builds up below the written target until a
    /// change is worth writing, at any sampling interval.
    eased: f64,
    /// When anemo last handed it back, for [`RECHECK_FOR`] after.
    handed_back: Option<Instant>,
    /// The last target anemo wrote. A fan that turns manual again at this target (or at its
    /// minimum) is anemo's late write; at another, another program has taken it.
    written: Option<f64>,
    /// The recheck made it anemo's again (it would not go back): going back then starts no
    /// new recheck, so anemo cannot end up fighting a program that keeps taking the fan.
    reclaimed: bool,
    /// While it failed: what it was asked for, when that may go better after a sleep.
    wish: Option<Request>,
}

impl Slot {
    /// anemo holds it, or is taking it: unlike one that would not go back, it is not on its way out.
    fn kept(&self) -> bool {
        self.state.target().is_some()
    }

    /// The speed it is held at, for the next request to go by: the one it was asked for, also while
    /// the guard has it at its maximum.
    fn speed(&self) -> Option<f64> {
        self.state.target().map(|target| self.fixed.unwrap_or(target))
    }

    fn asked_for(&self) -> bool {
        self.kept() && self.chosen
    }

    /// Held only along with a fan that was asked for.
    fn along(&self) -> bool {
        self.kept() && !self.chosen
    }

    /// anemo handed it back less than [`RECHECK_FOR`] ago.
    fn rechecking(&self, now: Instant) -> bool {
        self.handed_back.is_some_and(|t| now.saturating_duration_since(t) < RECHECK_FOR)
    }

    /// It reads manual at the last target anemo wrote, or where the system puts the target of a fan
    /// that was handed back, its minimum or, when the fan rests, 0: anemo's own mode write showing
    /// late, not another program, which sets a target of its own.
    fn late_write<S: SmcIo>(&self, smc: &S) -> bool {
        let at = |t: f64, rpm: f64| (t - rpm).abs() < 1.0;
        read_u8(smc, self.mode) == Ok(1)
            && read_f32(smc, self.target)
                .is_ok_and(|t| at(t, 0.0) || at(t, self.min) || self.written.is_some_and(|w| at(t, w)))
    }

    /// Its target reads lower than `rpm`, by more than a rounding.
    fn reads_below(&self, rpm: f64) -> bool {
        self.reads.is_some_and(|target| target < rpm - 1.0)
    }

    /// It follows this curve, or is being taken to.
    fn follows(&self, curve: &Curve) -> bool {
        let held = matches!(self.state, FanControl::Held { .. });
        self.kept() && !held && self.curve.as_ref() == Some(curve)
    }

    /// It is not anemo's from now on, for this reason.
    fn fail(&mut self, why: ControlError, now: Instant) {
        let may_pass = !matches!(why, ControlError::Busy | ControlError::NotPermitted | ControlError::Blind);
        let fan = self.index;
        self.wish = self.speed().filter(|_| self.chosen && may_pass).map(|rpm| match self.curve.take() {
            Some(curve) => Request::Follow { fan, curve },
            None => Request::Hold { fan, rpm },
        });
        // What it was held for until now says nothing of when to try again.
        (self.state, self.curve, self.fixed, self.last_try) = (FanControl::Failed(why), None, None, now);
        if why != ControlError::Busy {
            self.along_wait = (self.along_wait * 2).clamp(ALONG_AGAIN, ALONG_LONGEST);
        }
    }

    fn clamp(&self, rpm: f64) -> f64 {
        rpm.round().clamp(self.min.ceil(), self.max.floor())
    }

    /// The rpm a place in the range asks for.
    fn rpm_at(&self, fraction: f64) -> f64 {
        self.clamp(self.min + fraction.clamp(0.0, 1.0) * (self.max - self.min))
    }

    /// What its curve asks for at `celsius`, when it follows one and there is a reading.
    fn curve_rpm(&self, celsius: Option<f64>) -> Option<f64> {
        Some(self.rpm_at(self.curve.as_ref()?.fraction_at(celsius?)))
    }
}

pub struct Controller {
    slots: Vec<Slot>,
    ftst: Option<KeyInfo>,
    /// anemo wrote `Ftst=1` (or tried to) and has not written it back.
    unlocked: bool,
    /// When writing `Ftst` back was last tried.
    ftst_last_try: Option<Instant>,
    guard: Option<Guard>,
    blind_policy: BlindPolicy,
    /// [`Controller::unattended`].
    unattended: bool,
    /// When the guard began to act on a fan held at a speed, for [`GUARD_REPEATS`].
    trips: Vec<Instant>,
    /// It did too often: such a fan stays at its maximum.
    kept_at_max: bool,
    /// How long it was below [`COOL_CELSIUS`] since the guard last acted.
    cool_for: Duration,
    /// When it last read so, unless it has read warmer since.
    cool_at: Option<Instant>,
    /// Samples in a row without a CPU or GPU temperature.
    blind: u32,
    /// When the first of those was.
    blind_since: Instant,
    /// The hottest CPU or GPU sensor in the last sample, for the guard.
    hottest: Option<f64>,
    /// That, smoothed over time, for curves and the guard.
    smoothed: Option<f64>,
    smoothed_at: Instant,
    /// The time of the request or step at hand.
    now: Instant,
    /// When anemo last wrote `Ftst` back, for [`RECHECK_FOR`] after.
    ftst_back: Option<Instant>,
    /// When `Ftst` was last written back, by this anemo or the one before it, unless it was set
    /// since: see [`RECLAIM_WITHIN`].
    relocked: Option<Instant>,
    /// The recheck made `Ftst` anemo's again; writing it back then starts no new recheck.
    ftst_reclaimed: bool,
    /// Keys a killed anemo left held that no slot stands for (its range does not read now, say).
    left: Vec<Key>,
    /// When handing those back was last tried.
    left_last_try: Instant,
    /// [`ControlStatus::unlocked`], as last looked at.
    runs_none: bool,
    /// [`ControlStatus::awake`].
    awake: Option<Instant>,
}

impl Controller {
    /// The fans of `snapshot` that can be held: those with mode and target keys and a sane
    /// range. `None` when no CPU or GPU temperature reads, since the guard could not watch.
    pub fn new<S: SmcIo>(smc: &S, snapshot: &Snapshot, now: Instant) -> Option<Controller> {
        snapshot.hottest()?;
        Some(Controller::build(smc, snapshot, now))
    }

    /// The controller for when a killed anemo left the `stuck` keys held and
    /// [`hand_back_everything`] could not hand them back: they are anemo's from the start, as
    /// [`FanControl::NotBack`], so they are set to their maximum and retried like any other. It
    /// needs no temperature: the fans are on their way back, and at their maximum meanwhile.
    pub fn recovering<S: SmcIo>(smc: &S, snapshot: &Snapshot, now: Instant, stuck: &[Key]) -> Controller {
        let mut control = Controller::build(smc, snapshot, now);
        for &key in stuck {
            if let Some(i) = control.slots.iter().position(|s| s.mode.0 == key) {
                control.slots[i].state = control.not_back(smc, i);
            } else if key == FTST && control.ftst.is_some() {
                control.unlocked = true;
            } else {
                control.left.push(key);
            }
        }
        control
    }

    fn build<S: SmcIo>(smc: &S, snapshot: &Snapshot, now: Instant) -> Controller {
        // A key of the type and size anemo writes, else none.
        let field = |index: u8, name: &str, ty: Key, size: u32| {
            let key = Key::fan(index, name)?;
            smc.key_info(key).ok().filter(|i| i.ty == ty && i.size == size).map(|info| (key, info))
        };
        let slots = snapshot
            .fans
            .iter()
            .filter_map(|f| {
                let (min, max) = (f.min?, f.max?);
                let sane = min > 0.0 && max.is_finite() && max < MAX_PLAUSIBLE_RPM && min.ceil() <= max.floor();
                sane.then_some(())?;
                Some(Slot {
                    index: f.index,
                    mode: field(f.index, "Md", value::UI8, 1)?,
                    target: field(f.index, "Tg", value::FLT, 4)?,
                    min,
                    max,
                    state: FanControl::System,
                    chosen: false,
                    actual: f.actual,
                    reads: None,
                    last_try: now,
                    taking_since: now,
                    unlocking: false,
                    retakes: Vec::new(),
                    curve: None,
                    fixed: None,
                    own: Preset::Balanced.curve(),
                    along_wait: Duration::ZERO,
                    curve_at: now,
                    eased: 0.0,
                    handed_back: None,
                    written: None,
                    reclaimed: false,
                    wish: None,
                })
            })
            .collect();
        let ftst = smc.key_info(FTST).ok().filter(|i| i.ty == value::UI8 && i.size == 1);
        let hottest = snapshot.hottest();
        Controller {
            slots,
            ftst,
            unlocked: false,
            ftst_last_try: None,
            guard: None,
            blind_policy: BlindPolicy::default(),
            unattended: false,
            trips: Vec::new(),
            kept_at_max: false,
            cool_for: Duration::ZERO,
            cool_at: None,
            blind: 0,
            blind_since: now,
            hottest,
            smoothed: hottest,
            smoothed_at: now,
            now,
            ftst_back: None,
            relocked: None,
            ftst_reclaimed: false,
            left: Vec::new(),
            left_last_try: now,
            runs_none: false,
            awake: None,
        }
    }

    /// The same controller, doing `policy` when no CPU or GPU sensor can be read.
    pub fn with_blind(mut self, policy: BlindPolicy) -> Controller {
        self.blind_policy = policy;
        self
    }

    /// The same controller, for when no one may be there to see to a fan held at a speed:
    /// - it remembers that speed while the guard acts, and once the guard lets go eases down to it by
    ///   [`CURVE_EASE_RPM_PER_S`]. Asked for another speed meanwhile, it goes by that one;
    /// - when the guard acts too often it stays at its maximum until it is cool for long
    ///   ([`ControlStatus::kept_at_max`]), whatever speed it is asked for;
    /// - a fan lost in the Mac's sleep that is asked for again follows its curve as edited since;
    /// - when no CPU or GPU sensor can be read, every fan goes back: [`BlindPolicy::Release`].
    ///
    /// That the guard acted too often is forgotten with the controller. A caller that drops it, or
    /// ends, and holds fans again later is to keep [`keeps_at_max`](Self::keeps_at_max) and give it
    /// to the next one ([`keeping_at_max`](Self::keeping_at_max)), else a speed that was too low is
    /// held anew.
    pub fn unattended(mut self) -> Controller {
        self.unattended = true;
        self.with_blind(BlindPolicy::Release)
    }

    /// Whether a fan held at a speed is to stay at its maximum, also while there is none
    /// ([`ControlStatus::kept_at_max`] tells only of fans that are held).
    pub fn keeps_at_max(&self) -> bool {
        self.kept_at_max
    }

    /// The same controller, taking over from one that said so in [`keeps_at_max`](Self::keeps_at_max):
    /// [`COOL_FOR`] starts anew. For an [`unattended`](Self::unattended) one.
    pub fn keeping_at_max(mut self, kept: bool) -> Controller {
        self.kept_at_max = kept;
        self
    }

    /// The same controller, taking over from an anemo that wrote `Ftst` back then.
    pub fn relocked_at(mut self, then: Option<Instant>) -> Controller {
        self.relocked = then;
        self
    }

    /// When anemo wrote `Ftst` back, while the system may not have its fans again yet.
    pub fn relocked(&self, now: Instant) -> Option<Instant> {
        self.relocked.filter(|then| now.saturating_duration_since(*then) < RECLAIM_WITHIN)
    }

    pub fn status(&self) -> ControlStatus {
        let kept = self.slots.iter().filter(|s| s.kept());
        let fixed: Vec<(u8, f64)> = kept.filter_map(|s| Some((s.index, s.fixed?))).collect();
        ControlStatus {
            fans: self
                .slots
                .iter()
                .map(|s| (s.index, s.state))
                .chain(self.left.iter().filter_map(|k| Some((k.fan_index()?, FanControl::NotBack))))
                .collect(),
            guard: self.guard,
            unlock_not_back: (self.unlocked && !self.owns_any()) || self.left.contains(&FTST),
            along: self.along(),
            unlocked: self.runs_none,
            awake: self.awake,
            kept_at_max: self.kept_at_max && !fixed.is_empty(),
            fixed,
        }
    }

    /// Each fan that goes along, with the one it does.
    fn along(&self) -> Vec<(u8, u8)> {
        let asked = self.slots.iter().find(|s| s.asked_for());
        let stuck = || self.slots.iter().find(|s| s.state == FanControl::NotBack);
        let other = asked.or_else(stuck).map(|s| s.index).or_else(|| self.left.iter().find_map(|key| key.fan_index()));
        let along = self.slots.iter().filter(|s| s.along());
        other.map(|other| along.map(|s| (s.index, other)).collect()).unwrap_or_default()
    }

    /// Whether anemo has a fan, but for the one of index `than`, that does not only go along: one
    /// that was asked for, or one that did not go back yet. The unlock stays on for as long.
    fn has_other(&self, than: Option<u8>) -> bool {
        !self.left.is_empty() || self.slots.iter().any(|s| s.state.owned() && !s.along() && Some(s.index) != than)
    }

    /// Whether a fan is being taken or handed back, or the unlock: the caller should
    /// [`step`](Self::step) every [`RETRY_EVERY`].
    pub fn busy(&self) -> bool {
        self.slots.iter().any(|s| matches!(s.state, FanControl::Taking { .. } | FanControl::NotBack))
            || !self.left.is_empty()
            || (self.unlocked && !self.owns_any())
            || self.slots.iter().any(|s| s.rechecking(self.now))
            || self.ftst_rechecking(self.now)
    }

    /// `Ftst` was written back lately, and no fan anemo holds now relies on it.
    fn ftst_rechecking(&self, now: Instant) -> bool {
        !self.unlocked
            && !self.owns_any()
            && self.ftst_back.is_some_and(|t| now.saturating_duration_since(t) < RECHECK_FOR)
    }

    /// Whether anemo owns any fan: the guard must look every [`GUARD_EVERY`].
    pub fn owns_any(&self) -> bool {
        !self.left.is_empty() || self.slots.iter().any(|s| s.state.owned())
    }

    pub fn request<S: SmcIo>(&mut self, smc: &S, request: Request, now: Instant) {
        self.now = now;
        match request {
            // Not a number: nothing changes, and a fan on a curve stays on it.
            Request::Hold { rpm: by, .. } | Request::Step { by, .. } if !by.is_finite() => {}
            Request::Hold { fan, rpm } => {
                self.stop_following(fan);
                self.hold(smc, fan, rpm, now);
            }
            Request::HoldAll { rpm } => self.hold_all(smc, rpm, now),
            Request::StepAll { by } => {
                let speeds: Vec<f64> = self.slots.iter().filter_map(|s| s.speed().or(s.actual)).collect();
                let together = self.slots.iter().map(|s| s.speed()).collect::<Option<Vec<f64>>>();
                let from = match together {
                    Some(targets) if targets.windows(2).all(|w| (w[0] - w[1]).abs() < 1.0) => targets.first().copied(),
                    _ if !speeds.is_empty() => {
                        Some((speeds.iter().sum::<f64>() / speeds.len() as f64 / 100.0).round() * 100.0)
                    }
                    _ => None,
                };
                if let Some(from) = from {
                    self.hold_all(smc, from + by, now);
                }
            }
            Request::Step { fan, by } => {
                self.stop_following(fan);
                let Some(slot) = self.slots.iter().find(|s| s.index == fan) else { return };
                let from = slot.speed().or_else(|| slot.actual.map(|a| (a / 100.0).round() * 100.0));
                if let Some(from) = from {
                    self.hold(smc, fan, from + by, now);
                }
            }
            Request::Follow { fan, curve } => self.follow(smc, fan, curve, now),
            Request::FixAll => {
                let fans: Vec<(u8, Option<f64>)> = self
                    .slots
                    .iter()
                    .map(|s| (s.index, s.speed().or_else(|| s.actual.map(|a| (a / 100.0).round() * 100.0))))
                    .collect();
                for (fan, from) in fans {
                    if let Some(from) = from {
                        self.stop_following(fan);
                        self.hold(smc, fan, from, now);
                    }
                }
            }
            Request::FollowAll { curves } => {
                for (fan, curve) in curves {
                    self.follow(smc, fan, curve, now);
                }
            }
            Request::Curve { fan, curve } => {
                if let Some(i) = self.slots.iter().position(|s| s.index == fan) {
                    if self.unattended
                        && let Some(Request::Follow { curve: lost, .. }) = &mut self.slots[i].wish
                    {
                        *lost = curve.clone();
                    }
                    self.slots[i].own = curve;
                    if self.slots[i].along() {
                        self.go_along(smc, i);
                    }
                }
            }
            Request::Release { fan } => {
                if let Some(i) = self.slots.iter().position(|s| s.index == fan) {
                    if self.has_other(Some(fan)) && self.slots[i].kept() && self.unlock_on(smc) {
                        self.go_along(smc, i);
                    } else {
                        self.release(smc, i, false);
                    }
                }
            }
            Request::ReleaseAll => {
                for i in 0..self.slots.len() {
                    self.release(smc, i, false);
                }
            }
        }
        self.keep_together(smc);
        if !self.owns_any() {
            self.guard = None;
        }
        self.settle(smc, Some(now));
    }

    /// Moves control along: retries fans being taken or handed back, retakes held fans the
    /// system took back, and runs the guard. `snapshot` is a fresh reading, when there is one.
    pub fn step<S: SmcIo>(&mut self, smc: &S, snapshot: Option<&Snapshot>, now: Instant) {
        self.now = now;
        if let Some(snap) = snapshot {
            for slot in &mut self.slots {
                let fan = snap.fans.iter().find(|f| f.index == slot.index);
                (slot.actual, slot.reads) = (fan.and_then(|f| f.actual), fan.and_then(|f| f.target));
            }
            self.hottest = snap.hottest();
            self.smoothed =
                curve::smoothed(self.smoothed, self.hottest, now.saturating_duration_since(self.smoothed_at));
            self.smoothed_at = now;
            self.guard(smc, snap.hottest_that_reads());
            if self.guard.is_none() {
                self.follow_curves(smc, now);
            } else {
                // Curves ease down from the moment the guard lets go, not from before it held.
                for slot in &mut self.slots {
                    slot.curve_at = now;
                }
            }
        }
        for i in 0..self.slots.len() {
            let slot = &self.slots[i];
            let since_try = now.saturating_duration_since(slot.last_try);
            match slot.state {
                FanControl::Taking { target } if since_try >= RETRY_EVERY => {
                    // While the system took it back, another program took it: that is not anemo's
                    // to hand back, so nothing is written.
                    if !slot.unlocking && read_u8(smc, slot.mode) == Ok(1) && !slot.late_write(smc) {
                        self.slots[i].fail(ControlError::Busy, now);
                        continue;
                    }
                    self.slots[i].last_try = now;
                    if self.on_its_way_back(smc, i) {
                        continue;
                    }
                    match write_u8(smc, self.slots[i].mode, 1) {
                        Ok(()) => self.hold_at(smc, i, target),
                        Err(e) => self.refused(smc, i, e, now),
                    }
                }
                FanControl::NotBack if since_try >= NOT_BACK_RETRY => {
                    self.slots[i].last_try = now;
                    if release_once(smc, self.slots[i].mode, &[0, 3]).is_ok() {
                        let slot = &mut self.slots[i];
                        slot.state = FanControl::System;
                        (slot.curve, slot.fixed) = (None, None);
                        if !slot.reclaimed {
                            slot.handed_back = Some(now);
                        }
                    }
                }
                // Just handed back, and manual again at anemo's target: a write of anemo's landed
                // late. Hand it back again, and if it will not go, it is anemo's again, as any
                // fan that will not go back. At another target, or after a while, whoever holds
                // it is someone else.
                FanControl::System | FanControl::Failed(_) if slot.rechecking(now) => {
                    let mode = slot.mode;
                    if slot.late_write(smc) && release_field(smc, mode, &[0, 3]).is_err() {
                        self.slots[i].last_try = now;
                        self.slots[i].reclaimed = true;
                        self.slots[i].state = self.not_back(smc, i);
                    }
                }
                FanControl::Held { target } | FanControl::Following { target } => {
                    let mode =
                        snapshot.and_then(|s| s.fans.iter().find(|f| f.index == slot.index)).and_then(|f| f.mode);
                    let taken_back = mode.is_some_and(|m| m != FanMode::Manual);
                    let rests = snapshot.is_some() && slot.reads_below(slot.min);
                    if (taken_back || rests) && since_try >= RETAKE_EVERY {
                        self.retake(smc, i, target, now);
                    }
                }
                _ => {}
            }
        }
        if !self.left.is_empty() && now.saturating_duration_since(self.left_last_try) >= NOT_BACK_RETRY {
            self.left_last_try = now;
            self.left.retain(|key| matches!(hand_back_key(smc, *key, false), Some(Err(_))));
        }
        if self.ftst_rechecking(now)
            && let Some(info) = self.ftst
            && read_u8(smc, (FTST, info)) == Ok(1)
            && release_field(smc, (FTST, info), &[0]).is_err()
        {
            // anemo's again to write back, which settle keeps trying.
            self.unlocked = true;
            self.ftst_reclaimed = true;
        }
        self.keep_together(smc);
        self.settle(smc, Some(now));
    }

    /// Every fan or none: while `Ftst` is set and anemo has one that was asked for, or that did not
    /// go back yet, takes the others along. Hands those back once it has no such fan any more.
    fn keep_together<S: SmcIo>(&mut self, smc: &S) {
        let unlocked = self.unlock_on(smc);
        let holds = self.has_other(None);
        for i in 0..self.slots.len() {
            let slot = &mut self.slots[i];
            if holds {
                let since_try = self.now.saturating_duration_since(slot.last_try);
                if matches!(slot.state, FanControl::Held { .. } | FanControl::Following { .. })
                    && since_try >= ALONG_STEADY
                {
                    slot.along_wait = Duration::ZERO;
                }
                let due = match slot.state {
                    FanControl::System => true,
                    FanControl::Failed(_) => since_try >= slot.along_wait,
                    _ => false,
                };
                // One that reads manual is another program's.
                if due && unlocked && self.hottest.is_some() && read_u8(smc, slot.mode) != Ok(1) {
                    self.go_along(smc, i);
                }
            } else {
                slot.along_wait = Duration::ZERO;
                if slot.along() {
                    self.release(smc, i, false);
                }
            }
        }
        self.runs_none = unlocked && (!self.unlocked || self.owns_any());
    }

    /// Has fan `i`, which nobody asks for, or not any more, follow its own curve along with another:
    /// at its maximum while the guard acts.
    fn go_along<S: SmcIo>(&mut self, smc: &S, i: usize) {
        let slot = &mut self.slots[i];
        slot.chosen = false;
        if slot.follows(&slot.own) {
            return;
        }
        (slot.curve, slot.fixed) = (Some(slot.own.clone()), None);
        slot.curve_at = self.now;
        let max = slot.max.floor();
        let rpm = if self.guard.is_some() { max } else { slot.curve_rpm(self.smoothed).unwrap_or(max) };
        match slot.state {
            FanControl::Held { .. } | FanControl::Following { .. } => self.hold_at(smc, i, rpm),
            FanControl::Taking { .. } => slot.state = FanControl::Taking { target: rpm },
            FanControl::NotBack => {}
            FanControl::System | FanControl::Failed(_) => {
                slot.retakes.clear();
                self.take(smc, i, rpm, self.now, true);
            }
        }
    }

    /// The Mac woke from sleep: held fans the system took back wait [`RETAKE_EVERY`] from now
    /// before anemo takes them again, as the firmware settles. It may be in the dark, for its own
    /// upkeep: that it woke for its user is for [`awake`](Self::awake) to say.
    pub fn woke(&mut self, now: Instant) {
        self.awake = None;
        for slot in self.slots.iter_mut().filter(|s| s.state.owned()) {
            slot.last_try = now;
        }
    }

    /// The Mac woke for its user.
    pub fn awake(&mut self, now: Instant) {
        self.awake = Some(now);
    }

    /// What to request again now: each fan that failed while the Mac slept, or just after it, as it
    /// was asked for, once each time the Mac wakes for its user. The caller marks them as held first,
    /// as for any request.
    pub fn again(&self, now: Instant) -> Vec<Request> {
        let Some(awake) = self.awake.filter(|_| self.hottest.is_some()) else { return Vec::new() };
        // One that failed was last tried when it did. Asked for again, that is too late for another.
        let lost = |s: &&Slot| matches!(s.state, FanControl::Failed(_)) && s.last_try < awake + AGAIN_AFTER;
        let waited = |s: &&Slot| now.saturating_duration_since(awake.max(s.last_try)) >= AGAIN_AFTER;
        self.slots.iter().filter(lost).filter(waited).filter_map(|s| s.wish.clone()).collect()
    }

    /// Hands every fan anemo owns back to the system, and `Ftst` with them, waiting up to about
    /// 2 s for each key that does not come back at once: the last hand-back, when anemo ends.
    /// Whether everything came back; what did not stays [`FanControl::NotBack`].
    pub fn release_all<S: SmcIo>(&mut self, smc: &S) -> bool {
        let mut ok = true;
        for i in 0..self.slots.len() {
            ok &= self.release(smc, i, true);
        }
        self.left.retain(|key| matches!(hand_back_key(smc, *key, true), Some(Err(_))));
        ok &= self.left.is_empty();
        if !self.owns_any() {
            self.guard = None;
        }
        ok &= self.settle(smc, None);
        // What anemo handed back lately may still turn up as it was: watch it a little before
        // anemo is gone and nothing can.
        let now = self.now;
        let fans: Vec<&Slot> = self.slots.iter().filter(|s| s.rechecking(now)).collect();
        let ftst = self.ftst.filter(|_| self.ftst_rechecking(now)).map(|info| (FTST, info));
        if !fans.is_empty() || ftst.is_some() {
            let steps = (EXIT_WATCH.as_millis() / 50).max(1);
            for _ in 0..steps {
                for slot in &fans {
                    if slot.late_write(smc) {
                        let _ = release_once(smc, slot.mode, &[0, 3]);
                    }
                }
                if let Some(field) = ftst
                    && read_u8(smc, field) == Ok(1)
                {
                    let _ = release_once(smc, field, &[0]);
                }
                sleep(Duration::from_millis(50));
            }
            ok &= fans.iter().all(|s| !s.late_write(smc));
            ok &= ftst.is_none_or(|f| read_u8(smc, f) == Ok(0));
        }
        ok
    }

    fn hold<S: SmcIo>(&mut self, smc: &S, fan: u8, rpm: f64, now: Instant) {
        let Some(i) = self.slots.iter().position(|s| s.index == fan) else { return };
        if !rpm.is_finite() {
            return;
        }
        let slot = &mut self.slots[i];
        let fixed = Some(slot.clamp(rpm)).filter(|_| self.unattended && slot.curve.is_none());
        // Asked for the speed it has or is on its way back to, it goes on as it was.
        if fixed.is_some() && fixed == slot.fixed && slot.kept() {
            return;
        }
        // While the guard acts, fans stay at their maximum.
        let at_max = self.guard.is_some() || (self.kept_at_max && fixed.is_some());
        let rpm = if at_max { slot.max.floor() } else { slot.clamp(rpm) };
        (slot.chosen, slot.fixed) = (true, fixed);
        match slot.state {
            FanControl::Held { .. } | FanControl::Following { .. } => self.hold_at(smc, i, rpm),
            FanControl::Taking { .. } => slot.state = FanControl::Taking { target: rpm },
            FanControl::NotBack => {}
            FanControl::System | FanControl::Failed(_) if self.hottest.is_none() => {
                slot.fail(ControlError::Blind, now);
            }
            FanControl::System | FanControl::Failed(_) => {
                slot.retakes.clear();
                self.take(smc, i, rpm, now, true);
            }
        }
    }

    /// Writes the mode (unless someone else holds the fan) and then the target.
    fn take<S: SmcIo>(&mut self, smc: &S, i: usize, rpm: f64, now: Instant, check_owner: bool) {
        let slot = &mut self.slots[i];
        slot.last_try = now;
        // Manual just after anemo handed it back is anemo's own write still showing, not
        // another program's.
        let just_back = slot.rechecking(now) && slot.late_write(smc);
        if check_owner && !just_back && read_u8(smc, slot.mode) == Ok(1) {
            slot.fail(ControlError::Busy, now);
            return;
        }
        // anemo's from here: whatever happens next, it is handed back.
        slot.state = FanControl::Taking { target: rpm };
        slot.taking_since = now;
        slot.unlocking = false;
        slot.handed_back = None;
        slot.reclaimed = false;
        let mode = slot.mode;
        if self.on_its_way_back(smc, i) {
            return;
        }
        match write_u8(smc, mode, 1) {
            Ok(()) => self.hold_at(smc, i, rpm),
            Err(e) => self.refused(smc, i, e, now),
        }
    }

    /// The system is about to take fan `i` back, as it does once `Ftst` was written back: taken now
    /// it would only run for a moment.
    fn on_its_way_back<S: SmcIo>(&self, smc: &S, i: usize) -> bool {
        self.relocked(self.now).is_some() && read_u8(smc, self.slots[i].mode) == Ok(0)
    }

    /// The mode write for fan `i`, being taken, was refused: unlocks it, leaves it to
    /// [`step`](Self::step) to try again, or gives it up.
    fn refused<S: SmcIo>(&mut self, smc: &S, i: usize, e: SmcError, now: Instant) {
        // The firmware holds the fan while its mode reads 3, and then it is to be unlocked, again
        // when the unlock was dropped (a sleep, another app).
        let held = read_u8(smc, self.slots[i].mode) == Ok(3);
        // An unlock made for another fan serves this one too.
        let unlocked = self.unlock_on(smc);
        let slot = &mut self.slots[i];
        if held && !slot.unlocking {
            slot.unlocking = true;
            slot.taking_since = now;
        }
        let waited = now.saturating_duration_since(slot.taking_since);
        let (limit, too_long) = if slot.unlocking || unlocked {
            (UNLOCK_TIMEOUT, ControlError::Timeout)
        } else {
            (RECLAIM_TIMEOUT, e.into())
        };
        match e {
            SmcError::Result(_) if waited >= limit => self.give_up(smc, i, too_long),
            SmcError::Result(_) if held => {
                if let Err(e) = self.unlock(smc) {
                    self.give_up(smc, i, e.into());
                }
            }
            // The mode reads 0 while the system lets go of the fan, and while it takes it back.
            SmcError::Result(_) if slot.unlocking || e.is_locked() => {}
            // Anything else (refused by IOKit, another result byte from a fan the firmware does
            // not hold, a value the request cannot carry): no unlock is written for it.
            _ => self.give_up(smc, i, e.into()),
        }
    }

    /// Answers the system taking a held fan back: takes it again, or lets it go after too many.
    fn retake<S: SmcIo>(&mut self, smc: &S, i: usize, target: f64, now: Instant) {
        let slot = &mut self.slots[i];
        slot.retakes.retain(|t| now.saturating_duration_since(*t) < RETAKE_WINDOW);
        if slot.retakes.len() >= MAX_RETAKES {
            self.give_up(smc, i, ControlError::TakenBack);
            return;
        }
        slot.retakes.push(now);
        self.take(smc, i, target, now, false);
    }

    /// Whether `Ftst` is set, by anemo or by another program. For a moment after it was written back
    /// it can read so still.
    fn unlock_on<S: SmcIo>(&self, smc: &S) -> bool {
        self.relocked(self.now).is_none() && self.ftst.is_some_and(|info| read_u8(smc, (FTST, info)) == Ok(1))
    }

    /// Makes sure `Ftst` reads 1. When it already does, someone (anemo, or another program)
    /// unlocked it: anemo does not claim it. Otherwise anemo claims it before writing, so a
    /// write that errs but lands is still undone.
    fn unlock<S: SmcIo>(&mut self, smc: &S) -> Result<(), SmcError> {
        let Some(info) = self.ftst else { return Err(SmcError::Result(crate::smc::RESULT_NO_KEY)) };
        if read_u8(smc, (FTST, info)) == Ok(1) {
            return Ok(());
        }
        self.unlocked = true;
        self.ftst_reclaimed = false;
        self.relocked = None;
        write_u8(smc, (FTST, info), 1)
    }

    fn hold_at<S: SmcIo>(&mut self, smc: &S, i: usize, rpm: f64) {
        match write_f32(smc, self.slots[i].target, rpm) {
            Ok(()) => {
                let slot = &mut self.slots[i];
                (slot.written, slot.reads, slot.eased) = (Some(rpm), None, rpm);
                slot.state = if slot.curve.is_some() {
                    FanControl::Following { target: rpm }
                } else {
                    FanControl::Held { target: rpm }
                };
            }
            Err(e) => self.give_up(smc, i, e.into()),
        }
    }

    /// Has `fan` follow `curve`. A new curve takes effect at once, up or down, but not past the
    /// guard; without a temperature to read it, the fan goes to its maximum. One that follows it
    /// already, if only along with another, goes on as it was.
    fn follow<S: SmcIo>(&mut self, smc: &S, fan: u8, curve: Curve, now: Instant) {
        let Some(i) = self.slots.iter().position(|s| s.index == fan) else { return };
        let slot = &mut self.slots[i];
        slot.own = curve.clone();
        if slot.follows(&curve) {
            slot.chosen = true;
            return;
        }
        (slot.curve, slot.fixed) = (Some(curve), None);
        slot.curve_at = now;
        let rpm = slot.curve_rpm(self.smoothed).unwrap_or(slot.max.floor());
        self.hold(smc, fan, rpm, now);
    }

    /// Holds every fan at `rpm`, within the range they share.
    fn hold_all<S: SmcIo>(&mut self, smc: &S, rpm: f64, now: Instant) {
        let low = self.slots.iter().map(|s| s.min).fold(f64::MIN, f64::max);
        let high = self.slots.iter().map(|s| s.max).fold(f64::MAX, f64::min);
        if self.slots.is_empty() || !rpm.is_finite() || low > high {
            return;
        }
        let rpm = rpm.clamp(low, high);
        let fans: Vec<u8> = self.slots.iter().map(|s| s.index).collect();
        for fan in fans {
            self.stop_following(fan);
            self.hold(smc, fan, rpm, now);
        }
    }

    fn stop_following(&mut self, fan: u8) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.index == fan) {
            slot.curve = None;
        }
    }

    /// Sets each fan that follows a curve to what the curve asks for now: up at once, down by at
    /// most [`CURVE_EASE_RPM_PER_S`], and only changes of [`CURVE_MIN_CHANGE`] or more, or the
    /// step that reaches the fan's minimum or maximum. In the same way brings an unattended fan that
    /// the guard sent to its maximum back to the speed it was asked for, unless it is to stay there.
    fn follow_curves<S: SmcIo>(&mut self, smc: &S, now: Instant) {
        for i in 0..self.slots.len() {
            let slot = &mut self.slots[i];
            let (target, wanted) = match slot.state {
                // Without a temperature the fan keeps its target (the guard deals with that).
                FanControl::Following { target } => (target, slot.curve_rpm(self.smoothed)),
                FanControl::Held { target } if !self.kept_at_max => (target, slot.fixed),
                // It eases down from when it may, not from before.
                _ => {
                    if slot.fixed.is_some() {
                        slot.curve_at = now;
                    }
                    continue;
                }
            };
            let elapsed = now.saturating_duration_since(slot.curve_at).as_secs_f64();
            slot.curve_at = now;
            let Some(wanted) = wanted else { continue };
            slot.eased =
                if wanted >= slot.eased { wanted } else { wanted.max(slot.eased - CURVE_EASE_RPM_PER_S * elapsed) };
            let next = slot.clamp(slot.eased);
            let at_an_end = next <= slot.min.ceil() || next >= slot.max.floor() || slot.fixed == Some(next);
            if next != target && ((next - target).abs() >= CURVE_MIN_CHANGE || at_an_end) {
                self.hold_at(smc, i, next);
            }
        }
    }

    /// Hands fan `i` back and records why. The mode is handed back whatever the state says;
    /// when it already reads automatic (a refused write), nothing is written. When it will not
    /// go back, the fan stays owned as [`FanControl::NotBack`].
    fn give_up<S: SmcIo>(&mut self, smc: &S, i: usize, why: ControlError) {
        let back = release_field(smc, self.slots[i].mode, &[0, 3]).is_ok();
        self.slots[i].fail(why, self.now);
        if back {
            self.slots[i].handed_back = Some(self.now);
        } else {
            self.slots[i].state = self.not_back(smc, i);
        }
    }

    /// A fan whose mode would not go back stays manual at the last target anemo wrote: make that
    /// its maximum, as best it can, so it is left fast rather than slow.
    fn not_back<S: SmcIo>(&mut self, smc: &S, i: usize) -> FanControl {
        let slot = &mut self.slots[i];
        if write_f32(smc, slot.target, slot.max.floor()).is_ok() {
            slot.written = Some(slot.max.floor());
        }
        FanControl::NotBack
    }

    /// Hands fan `i` back if anemo owns it. Whether it came back. A fan already
    /// [`FanControl::NotBack`] gets one quick try unless `wait`, so repeated requests never
    /// stall the device thread; `wait` (the last hand-back) waits up to about 2 s.
    fn release<S: SmcIo>(&mut self, smc: &S, i: usize, wait: bool) -> bool {
        let slot = &mut self.slots[i];
        (slot.curve, slot.fixed) = (None, None);
        match slot.state {
            FanControl::Held { .. }
            | FanControl::Following { .. }
            | FanControl::Taking { .. }
            | FanControl::NotBack => {
                let quick = slot.state == FanControl::NotBack && !wait;
                let tried =
                    if quick { release_once(smc, slot.mode, &[0, 3]) } else { release_field(smc, slot.mode, &[0, 3]) };
                if tried.is_ok() {
                    self.slots[i].state = FanControl::System;
                    self.slots[i].handed_back = Some(self.now);
                    true
                } else {
                    self.slots[i].state = self.not_back(smc, i);
                    false
                }
            }
            FanControl::Failed(_) => {
                slot.state = FanControl::System;
                true
            }
            FanControl::System => true,
        }
    }

    /// The guard: every fan anemo owns, and while `Ftst` is set every one that no other program
    /// holds, goes to its maximum while the smoothed hottest CPU or GPU
    /// sensor is at [`GUARD_CELSIUS`], a single reading at [`GUARD_SPIKE_CELSIUS`], or none
    /// reads; it lets go once the smoothed hottest is [`GUARD_HYSTERESIS`] below. The fans stay
    /// where they are then: curves ease down, held fans wait for the user, or when
    /// [`unattended`](Self::unattended) ease down too. With
    /// [`BlindPolicy::Release`], when none reads the fans go back to the system instead. Reads
    /// the sample `step` took in, and of it `spike`, the hottest of whatever sensors read.
    fn guard<S: SmcIo>(&mut self, smc: &S, spike: Option<f64>) {
        let (raw, smoothed) = (self.hottest, self.smoothed);
        self.blind = if raw.is_some() { 0 } else { self.blind + 1 };
        if self.blind <= 1 {
            self.blind_since = self.now;
        }
        let blind_for = self.now.saturating_duration_since(self.blind_since);
        let spike = spike.filter(|r| *r >= GUARD_SPIKE_CELSIUS);
        let trip = match (raw, smoothed) {
            _ if spike.is_some() => spike.map(Guard::Hot),
            (Some(_), Some(s)) if s >= GUARD_CELSIUS => Some(Guard::Hot(s)),
            (None, _) if self.blind >= BLIND_SAMPLES && blind_for >= BLIND_FOR => Some(Guard::Blind),
            _ => None,
        };
        self.look_for_cool(trip.is_some());
        if !self.owns_any() {
            self.guard = None;
            return;
        }
        if let Some(trip) = trip {
            if matches!(trip, Guard::Hot(_)) && !matches!(self.guard, Some(Guard::Hot(_))) {
                self.count_trip();
            }
            self.guard = Some(trip);
            let hand_back = trip == Guard::Blind && self.blind_policy == BlindPolicy::Release;
            // Those that are not anemo's then have nobody else who would speed them up.
            let parked = !hand_back && self.unlock_on(smc);
            for i in 0..self.slots.len() {
                let max = self.slots[i].max.floor();
                match self.slots[i].state {
                    // A fan that did not go back is `step`'s to retry, at its maximum meanwhile.
                    FanControl::Held { .. } | FanControl::Following { .. } | FanControl::Taking { .. } if hand_back => {
                        self.give_up(smc, i, ControlError::Blind)
                    }
                    FanControl::Held { target } | FanControl::Following { target }
                        if target < max || self.slots[i].reads_below(max) =>
                    {
                        self.hold_at(smc, i, max)
                    }
                    FanControl::Taking { .. } => self.slots[i].state = FanControl::Taking { target: max },
                    FanControl::NotBack => {
                        let _ = write_f32(smc, self.slots[i].target, max);
                    }
                    FanControl::System | FanControl::Failed(_)
                        if parked && read_u8(smc, self.slots[i].mode) != Ok(1) =>
                    {
                        self.go_along(smc, i)
                    }
                    _ => {}
                }
            }
            return;
        }
        match (self.guard, raw, smoothed) {
            (Some(_), Some(_), Some(s)) if s < GUARD_CELSIUS - GUARD_HYSTERESIS => self.guard = None,
            // The sensors read again, still warm: say so rather than that none reads.
            (Some(Guard::Blind), Some(_), Some(s)) => self.guard = Some(Guard::Hot(s)),
            _ => {}
        }
    }

    /// The guard begins to act on heat: when it did so too often lately while a fan was held at a
    /// speed, that fan is to stay at its maximum.
    fn count_trip(&mut self) {
        if !self.slots.iter().any(|s| s.kept() && s.fixed.is_some()) {
            return;
        }
        let now = self.now;
        self.trips.retain(|t| now.saturating_duration_since(*t) < GUARD_REPEATS_WITHIN);
        self.trips.push(now);
        self.kept_at_max |= self.trips.len() >= GUARD_REPEATS;
    }

    /// Ends that once it was cool for [`COOL_FOR`] in all since the guard last acted. A single sample without a temperature
    /// says nothing; more of them `trip` the guard as heat does, whether anemo has a fan or not.
    fn look_for_cool(&mut self, trip: bool) {
        if trip {
            (self.cool_for, self.cool_at) = (Duration::ZERO, None);
        } else if self.smoothed.is_none_or(|s| s >= COOL_CELSIUS) {
            self.cool_at = None;
        } else if self.hottest.is_some() {
            if let Some(then) = self.cool_at.replace(self.now) {
                self.cool_for += self.now.saturating_duration_since(then).min(COOL_STEP);
            }
            if self.kept_at_max && self.cool_for >= COOL_FOR {
                self.kept_at_max = false;
                self.trips.clear();
            }
        }
    }

    /// Writes `Ftst` back once anemo owns no fan, if anemo set it. Whether it is back. With
    /// `now`, one quick try per [`NOT_BACK_RETRY`]; without, the last hand-back, which waits.
    fn settle<S: SmcIo>(&mut self, smc: &S, now: Option<Instant>) -> bool {
        if !self.unlocked || self.owns_any() {
            return true;
        }
        let Some(info) = self.ftst else { return true };
        let back = match now {
            None => {
                self.relocked = Some(Instant::now());
                release_field(smc, (FTST, info), &[0])
            }
            Some(now) => {
                if self.ftst_last_try.is_some_and(|t| now.saturating_duration_since(t) < NOT_BACK_RETRY) {
                    return false;
                }
                (self.ftst_last_try, self.relocked) = (Some(now), Some(now));
                release_once(smc, (FTST, info), &[0])
            }
        };
        self.unlocked = back.is_err();
        if back.is_ok() && !self.ftst_reclaimed {
            self.ftst_back = Some(now.unwrap_or(self.now));
        }
        back.is_ok()
    }
}

/// Whether `Ftst` is set.
pub fn unlocked<S: SmcIo>(smc: &S) -> bool {
    smc.key_info(FTST).is_ok_and(|info| read_u8(smc, (FTST, info)) == Ok(1))
}

/// Hands every fan back to the system (mode 1 to 0), then `Ftst` to 0: for recovery after
/// anemo was killed while holding fans. It asks the SMC for every fan key directly, without a
/// sample. Each key and how it reads after, or why it did not come back; a key the SMC would not
/// tell about did not, only one it does not have is left out. A fan that did not come back is set
/// to its maximum, as best it can: nothing may be there to speed it up with heat.
pub fn hand_back_everything<S: SmcIo>(smc: &S) -> Vec<(Key, Result<u8, SmcError>)> {
    let fans = (0..10).filter_map(|n| Key::fan(n, "Md"));
    fans.chain([FTST]).filter_map(|key| Some((key, hand_back_key(smc, key, true)?))).collect()
}

/// Hands one fan's mode, or `Ftst`, back, trying for about 2 s or, without `wait`, once. A fan
/// that does not come back is set to its maximum. `None` when the SMC does not have the key.
fn hand_back_key<S: SmcIo>(smc: &S, key: Key, wait: bool) -> Option<Result<u8, SmcError>> {
    let fine: &[u8] = if key == FTST { &[0] } else { &[0, 3] };
    let result = match smc.key_info(key) {
        Ok(info) if wait => hand_back(smc, (key, info), fine),
        Ok(info) => hand_back_once(smc, (key, info), fine),
        Err(e) if e.is_missing_key() => return None,
        Err(e) => Err(e),
    };
    if result.is_err()
        && let Some(fan) = key.fan_index()
    {
        to_max(smc, fan);
    }
    Some(result)
}

/// Sets the target of `fan` to its maximum, when both keys read as they should.
fn to_max<S: SmcIo>(smc: &S, fan: u8) {
    let field = |name: &str| {
        let key = Key::fan(fan, name)?;
        smc.key_info(key).ok().filter(|i| i.ty == value::FLT && i.size == 4).map(|info| (key, info))
    };
    if let (Some(target), Some(max)) = (field("Tg"), field("Mx"))
        && let Ok(max) = read_f32(smc, max)
        && max > 0.0
        && max < MAX_PLAUSIBLE_RPM
    {
        let _ = write_f32(smc, target, max.floor());
    }
}

/// Writes 0 to a `ui8` key until it reads one of `fine` (read back, not trusted from the
/// write's answer), for about 2 s. Does nothing when it already reads a fine value.
fn hand_back<S: SmcIo>(smc: &S, field: Field, fine: &[u8]) -> Result<u8, SmcError> {
    let mut last = None;
    for attempt in 0..40 {
        if attempt > 0 {
            sleep(Duration::from_millis(50));
        }
        match hand_back_once(smc, field, fine) {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or(SmcError::Stuck { key: field.0, value: 1 }))
}

/// One try of [`hand_back`]: read, write 0 when needed, read again.
fn hand_back_once<S: SmcIo>(smc: &S, field: Field, fine: &[u8]) -> Result<u8, SmcError> {
    let reads_fine = || read_u8(smc, field).ok().filter(|v| fine.contains(v));
    if let Some(v) = reads_fine() {
        return Ok(v);
    }
    let written = write_u8(smc, field, 0);
    if let Some(v) = reads_fine() {
        return Ok(v);
    }
    Err(match (written, read_u8(smc, field)) {
        (Err(e), _) => e,
        (Ok(()), Ok(value)) => SmcError::Stuck { key: field.0, value },
        (Ok(()), Err(e)) => e,
    })
}

/// Hands back a key anemo wrote: writes 0 first whatever it reads, since a read just after
/// anemo's own write can still show the value before it, then reads it back.
fn release_once<S: SmcIo>(smc: &S, field: Field, fine: &[u8]) -> Result<u8, SmcError> {
    let written = write_u8(smc, field, 0);
    match read_u8(smc, field) {
        Ok(v) if fine.contains(&v) => Ok(v),
        Ok(value) => Err(written.err().unwrap_or(SmcError::Stuck { key: field.0, value })),
        Err(e) => Err(written.err().unwrap_or(e)),
    }
}

/// [`release_once`], then [`hand_back`]'s tries for about 2 s when it did not take.
fn release_field<S: SmcIo>(smc: &S, field: Field, fine: &[u8]) -> Result<u8, SmcError> {
    release_once(smc, field, fine).or_else(|_| hand_back(smc, field, fine))
}

fn read_u8<S: SmcIo>(smc: &S, (key, info): Field) -> Result<u8, SmcError> {
    let bytes = smc.read_with(key, info)?;
    bytes.first().copied().ok_or(SmcError::Size { key, want: 1, got: 0 })
}

fn write_u8<S: SmcIo>(smc: &S, (key, info): Field, v: u8) -> Result<(), SmcError> {
    smc.write_with(key, info, &[v])
}

fn read_f32<S: SmcIo>(smc: &S, (key, info): Field) -> Result<f64, SmcError> {
    let bytes = smc.read_with(key, info)?;
    let raw: [u8; 4] = bytes.as_slice().try_into().map_err(|_| SmcError::Size { key, want: 4, got: bytes.len() })?;
    Ok(f64::from(f32::from_le_bytes(raw)))
}

fn write_f32<S: SmcIo>(smc: &S, (key, info): Field, v: f64) -> Result<(), SmcError> {
    smc.write_with(key, info, &(v as f32).to_le_bytes())
}
