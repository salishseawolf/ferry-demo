//! The little fireworks round the cheapest way's fare (src/finder.rs puts a
//! canvas behind it, web/fireworks.rs draws them): each goes off at a spot
//! round the price, a new one each burst, as a flash, then sparks thrown
//! out all round that fall under gravity along parabolas, each living as
//! long as its own, whatever the flash does. Here, where everything is at
//! a moment, in CSS px from the price's middle (y down).

use std::f64::consts::TAU;

/// Each firework: seconds between its bursts, how far into its first it
/// starts, and its two colors (sparks alternate). Chosen to show on the
/// pale green card.
const FIREWORKS: [(f64, f64, &str, &str); 3] = [
    (1.7, 0.0, "#e5383b", "#f4a100"),
    (2.1, 0.8, "#1d7fe1", "#b0146a"),
    (2.5, 1.7, "#7b3fe4", "#e8590c"),
];
pub const SPARKS: usize = 8;
/// Where bursts go off round the price: within an ellipse this wide and
/// tall (px), from three quarters of the way out.
const RADIUS: (f64, f64) = (34.0, 17.0);
/// Sparks: speed (px/s), how long each lives (s), gravity (px/s/s), and
/// how it slows (1 none; more, a quicker burst that then hangs).
const SPEED: (f64, f64) = (28.0, 40.0);
const LIFE: (f64, f64) = (0.5, 0.9);
const GRAVITY: f64 = 70.0;
const DRAG: f64 = 1.6;
/// A spark's trail: how far back along its flight it reaches (s of
/// flight), burning away to two fifths of that.
const TRAIL_S: f64 = 0.3;
/// The flash: how long it lasts (s), and how big it gets (px).
const FLASH_S: f64 = 0.25;
const FLASH_PX: f64 = 4.0;

/// A spark at a moment: its head, the end of its trail, its color, and
/// how much of it shows (0 to 1).
#[derive(Clone, Debug, PartialEq)]
pub struct Spark {
    pub head: (f64, f64),
    pub tail: (f64, f64),
    pub color: &'static str,
    pub alpha: f64,
}

/// A flash at a moment: where, how big (px), its color, and how much
/// shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Flash {
    pub at: (f64, f64),
    pub radius: f64,
    pub color: &'static str,
    pub alpha: f64,
}

/// Everything showing at `t` (s, any steady clock).
pub fn at(t: f64) -> (Vec<Flash>, Vec<Spark>) {
    let (mut flashes, mut sparks) = (Vec::new(), Vec::new());
    for (k, &(beat, lead, one, two)) in FIREWORKS.iter().enumerate() {
        let since = t + lead;
        let burst = (since / beat).floor();
        let age = since - burst * beat;
        // This burst's own spot, turn, and sparks.
        let seed = (k as u64) << 32 ^ burst as i64 as u64;
        let roll = |n: u64| unit(seed.wrapping_mul(0x9e37_79b9).wrapping_add(n));
        let a = roll(0) * TAU;
        let out = 0.75 + 0.35 * roll(1);
        let spot = (RADIUS.0 * a.cos() * out, RADIUS.1 * a.sin() * out);
        if age < FLASH_S {
            // Swelling fast, then shrinking as it fades.
            let u = age / FLASH_S;
            let size = if u < 0.2 {
                0.3 + 6.5 * u
            } else {
                1.6 - (u - 0.2)
            };
            flashes.push(Flash {
                at: spot,
                radius: FLASH_PX * size,
                color: one,
                alpha: 1.0 - u,
            });
        }
        let turn = roll(2) * TAU;
        for m in 0..SPARKS {
            let r = |n: u64| roll(10 + 4 * m as u64 + n);
            let life = LIFE.0 + (LIFE.1 - LIFE.0) * r(0);
            if age >= life {
                continue;
            }
            let angle = turn + TAU * m as f64 / SPARKS as f64 + (r(1) - 0.5) * 0.6;
            let speed = SPEED.0 + (SPEED.1 - SPEED.0) * r(2);
            let (vx, vy) = (speed * angle.cos(), -speed * angle.sin());
            let u = age / life;
            // Flight time: fast out, then hanging, along the parabola.
            let s = life * (1.0 - (1.0 - u).powf(DRAG));
            sparks.push(Spark {
                head: flown(spot, (vx, vy), s),
                tail: flown(spot, (vx, vy), s - TRAIL_S * (1.0 - 0.6 * u)),
                color: if m % 2 == 0 { one } else { two },
                alpha: if u < 0.6 { 1.0 } else { (1.0 - u) / 0.4 },
            });
        }
    }
    (flashes, sparks)
}

/// Where a spark thrown from `spot` at velocity `v` (px/s) is after `s`
/// seconds of flight: on its parabola, gravity pulling down.
fn flown(spot: (f64, f64), v: (f64, f64), s: f64) -> (f64, f64) {
    let s = s.max(0.0);
    (spot.0 + v.0 * s, spot.1 + v.1 * s + GRAVITY * s * s / 2.0)
}

/// A number from 0 to 1 for `n`, the same each time (splitmix64).
fn unit(n: u64) -> f64 {
    let mut z = n.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first firework's first burst, as it goes off and a moment on.
    #[test]
    fn bursts_then_flies_out() {
        let colors = ["#e5383b", "#f4a100"];
        let mine = |t: f64| -> Vec<Spark> {
            (at(t).1.into_iter())
                .filter(|s| colors.contains(&s.color))
                .collect()
        };
        // Going off at 0: a flash, and all its sparks at the spot.
        let (flashes, _) = at(0.0);
        let spot = flashes[0].at;
        assert!(mine(0.0).iter().all(|s| s.head == spot));
        assert_eq!(mine(0.0).len(), SPARKS);
        // A third of a second on: the flash gone, the sparks flown out,
        // their trails behind them.
        assert!(at(0.3).0.iter().all(|f| f.at != spot));
        for s in mine(0.3) {
            let out = (s.head.0 - spot.0).hypot(s.head.1 - spot.1);
            assert!(out > 4.0, "{s:?}");
            assert_ne!(s.head, s.tail);
        }
    }

    #[test]
    fn sparks_fly_parabolas() {
        // Equal steps of flight: steady across, and falling faster and
        // faster, by gravity times the step squared each step.
        let f = |s| flown((0.0, 0.0), (30.0, -20.0), s);
        let (a, b, c) = (f(0.1), f(0.2), f(0.3));
        assert!((b.0 - a.0 - (c.0 - b.0)).abs() < 1e-9);
        let bend = c.1 - 2.0 * b.1 + a.1;
        assert!((bend - GRAVITY * 0.01).abs() < 1e-9, "{bend}");
    }

    #[test]
    fn each_burst_is_its_own() {
        // The first firework's second burst, 1.7 s on: somewhere else.
        let (one, _) = at(0.0);
        let (two, _) = at(1.7);
        assert_ne!(one[0].at, two[0].at);
        // And the same at the same moment.
        assert_eq!(at(3.3), at(3.3));
    }

    #[test]
    fn sparks_outlive_the_flash_and_go_out() {
        // At 0.4 s the first flash is gone but its sparks still show; by
        // 0.95 s every one has gone out (they live up to 0.9 s).
        let colors = ["#e5383b", "#f4a100"];
        let mine = |t: f64| {
            at(t)
                .1
                .into_iter()
                .filter(|s| colors.contains(&s.color))
                .count()
        };
        assert_eq!(mine(0.4), SPARKS);
        assert_eq!(mine(0.95), 0);
        for (_, sparks) in [at(0.2), at(0.7)] {
            assert!(sparks.iter().all(|s| (0.0..=1.0).contains(&s.alpha)));
        }
    }
}
