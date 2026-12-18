//! Overview charts: the burn-down of a pool that expires soon, and the
//! annotated 7-day runway bar.

use std::iter;

use chrono::{DateTime, Duration, Local, Utc};
use gpui::{prelude::*, *};

use crate::runway::{Outcome, Runway};
use crate::ui::*;
use crate::worker::QuotaPoint;

const CYCLE: Duration = Duration::days(7);

fn hours(span: Duration) -> f64 {
    span.num_seconds() as f64 / 3600.
}

/// A span as `2d4h`, `7h55m` or `12m`.
pub fn compact(span: Duration) -> String {
    let minutes = span.num_minutes().max(0);
    match (minutes / 1440, minutes / 60 % 24, minutes % 60) {
        (0, 0, 0) => "<1m".into(),
        (0, 0, m) => format!("{m}m"),
        (0, h, 0) => format!("{h}h"),
        (0, h, m) => format!("{h}h{m}m"),
        (d, 0, 0) => format!("{d}d"),
        (d, 0, m) => format!("{d}d{m}m"),
        (d, h, _) => format!("{d}d{h}h"),
    }
}

/// `dev@example.com` as `dev@`; a name without a domain cut to 12 characters.
pub fn handle(label: &str) -> String {
    match label.split_once('@') {
        Some((local, _)) => format!("{}@", local.chars().take(12).collect::<String>()),
        None => label.chars().take(12).collect(),
    }
}

/// One pool's weekly cycle: the burn so far and what the current pace leaves
/// unused at reset.
#[derive(Clone, Debug, PartialEq)]
pub struct BurnDown {
    /// `(fraction of the cycle, % left)` from the cycle start to now.
    pub actual: Vec<(f32, f32)>,
    pub now_frac: f32,
    pub remaining_pct: f64,
    pub projected_unused_pct: f64,
}

impl BurnDown {
    pub fn new(
        history: &[QuotaPoint],
        account: &str,
        pool: &str,
        remaining_pct: f64,
        resets_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Self {
        let start = resets_at - CYCLE;
        let frac = |at: DateTime<Utc>| (hours(at - start) / hours(CYCLE)) as f32;
        let now_frac = frac(now).clamp(0.02, 0.98);
        let cycle: Vec<_> = history
            .iter()
            .filter(|p| {
                p.account == account
                    && p.pool == pool
                    && p.at > start
                    && p.at < now
                    && (p.resets_at - resets_at).abs() <= Duration::hours(1)
            })
            .collect();
        let actual = iter::once((0., 100.))
            .chain(cycle.iter().map(|p| {
                (
                    frac(p.at).min(now_frac),
                    (100. - p.used_percent).clamp(0., 100.) as f32,
                )
            }))
            .chain(iter::once((now_frac, remaining_pct as f32)))
            .collect();
        let per_hour = recent_pace(&cycle, now)
            .unwrap_or_else(|| (100. - remaining_pct) / hours(now - start).max(1.));
        BurnDown {
            actual,
            now_frac,
            remaining_pct,
            projected_unused_pct: (remaining_pct - per_hour * hours(resets_at - now).max(0.))
                .clamp(0., remaining_pct),
        }
    }
}

/// Percent per hour burned over the last day of `cycle`, which runs oldest
/// first.
fn recent_pace(cycle: &[&QuotaPoint], now: DateTime<Utc>) -> Option<f64> {
    let day: Vec<_> = cycle
        .iter()
        .filter(|p| p.at >= now - Duration::hours(24))
        .collect();
    let delta: f64 = day
        .windows(2)
        .map(|w| (w[1].used_percent - w[0].used_percent).max(0.))
        .sum();
    let span = hours(day.last()?.at - day.first()?.at);
    (span >= 0.5 && delta >= 1.).then(|| delta / span)
}

fn tint(swatch: Swatch, alpha: f32) -> Rgba {
    let mut color = paint(swatch);
    color.a = alpha;
    color
}

fn stroke(window: &mut Window, points: &[Point<Pixels>], width: f32, dash: f32, color: Rgba) {
    let Some((first, rest)) = points.split_first() else {
        return;
    };
    let mut path = PathBuilder::stroke(px(width));
    if dash > 0. {
        path = path.dash_array(&[px(dash), px(dash * 0.75)]);
    }
    path.move_to(*first);
    for &p in rest {
        path.line_to(p);
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn dot(window: &mut Window, center: Point<Pixels>, radius: f32, color: Rgba) {
    let r = px(radius);
    window.paint_quad(
        fill(
            Bounds::new(center - point(r, r), size(r * 2., r * 2.)),
            color,
        )
        .corner_radii(r),
    );
}

/// A label whose anchor sits at `frac` of the parent's width.
fn anchored(frac: f32, align: Align, child: Div) -> Div {
    let d = div().absolute().top_0();
    match align {
        Align::Left => d.left(relative(frac)).child(child),
        Align::Right => d.right(relative(1. - frac)).child(child),
        Align::Center => d
            .left(relative(frac))
            .w(px(0.))
            .flex()
            .justify_center()
            .child(child),
    }
}

pub fn burndown_chart(data: &BurnDown, burn: bool) -> Div {
    let accent = if burn { RED } else { AMBER };
    let now_frac = data.now_frac;
    stack()
        .gap(px(2.))
        .child(
            row()
                .gap(px(6.))
                .child(
                    stack()
                        .w(px(30.))
                        .h(px(62.))
                        .justify_between()
                        .items_end()
                        .child(label("100%", 10., MUTED))
                        .child(label("0%", 10., MUTED)),
                )
                .child(
                    div()
                        .flex_1()
                        .h(px(62.))
                        .child(burndown_canvas(data.clone(), accent)),
                ),
        )
        .child(
            div().pl(px(36.)).child(
                div()
                    .relative()
                    .h(px(14.))
                    .child(label("Cycle start", 10., MUTED).absolute().left_0())
                    .when((0.18..=0.82).contains(&now_frac), |d| {
                        d.child(anchored(
                            now_frac,
                            Align::Center,
                            bold("Now", 10., INK).whitespace_nowrap(),
                        ))
                    })
                    .child(bold("Reset", 10., accent).absolute().right_0()),
            ),
        )
}

fn burndown_canvas(data: BurnDown, accent: Swatch) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            const INSET: f32 = 4.;
            let (w, h) = (
                f32::from(bounds.size.width) - INSET,
                f32::from(bounds.size.height) - 2. * INSET,
            );
            let at = |x: f32, left: f32| {
                bounds.origin + point(px(x * w), px(INSET + (1. - left / 100.) * h))
            };
            for left in [100., 50., 0.] {
                let y = at(0., left).y;
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.origin.x, y - px(0.5)),
                        size(bounds.size.width, px(1.)),
                    ),
                    paint(LINE),
                ));
            }
            stroke(
                window,
                &[at(0., 100.), at(1., 0.)],
                1.25,
                3.,
                tint(MUTED, 0.45),
            );
            let current = at(data.now_frac, data.remaining_pct as f32);
            let unused = at(1., data.projected_unused_pct as f32);
            if data.projected_unused_pct > 0.5 {
                let mut wedge = PathBuilder::fill();
                wedge.add_polygon(&[current, unused, at(1., 0.)], true);
                if let Ok(wedge) = wedge.build() {
                    window.paint_path(wedge, tint(accent, 0.24));
                }
            }
            window.paint_quad(fill(
                Bounds::new(
                    point(current.x - px(0.5), bounds.origin.y + px(INSET)),
                    size(px(1.), px(h)),
                ),
                tint(INK, 0.35),
            ));
            let actual: Vec<_> = data.actual.iter().map(|&(x, y)| at(x, y)).collect();
            stroke(window, &actual, 2., 0., paint(VIOLET));
            stroke(window, &[current, unused], 2., 4., paint(accent));
            dot(window, current, 3.5, paint(accent));
            dot(window, unused, 3., paint(accent));
        },
    )
    .size_full()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A milestone label above or below the runway bar.
#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    pub frac: f32,
    pub label: String,
    pub tone: Tone,
    pub align: Align,
}

/// The narrowest runway bar the window allows, and the size of chip text.
const MIN_BAR_PX: f32 = 480.;
const CHAR_PX: f32 = 6.4;
const CHIP_PAD_PX: f32 = 16.;
const PIN_GAP_PX: f32 = 8.;

impl Pin {
    fn new(frac: f32, label: String, tone: Tone) -> Self {
        let align = match frac {
            f if f < 0.2 => Align::Left,
            f if f > 0.8 => Align::Right,
            _ => Align::Center,
        };
        Pin {
            frac,
            label,
            tone,
            align,
        }
    }

    /// The share of the narrowest bar the pin covers.
    pub fn extent(&self) -> (f32, f32) {
        let w = (self.label.chars().count() as f32 * CHAR_PX + CHIP_PAD_PX) / MIN_BAR_PX;
        match self.align {
            Align::Left => (self.frac, self.frac + w),
            Align::Right => (self.frac - w, self.frac),
            Align::Center => (self.frac - w / 2., self.frac + w / 2.),
        }
    }

    fn clear_of(&self, placed: &[Pin], spacing: f32) -> bool {
        let pad = PIN_GAP_PX / MIN_BAR_PX;
        let (a0, a1) = self.extent();
        placed.iter().all(|p| {
            let (b0, b1) = p.extent();
            (p.frac - self.frac).abs() >= spacing && (a1 + pad <= b0 || b1 + pad <= a0)
        })
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct Pins {
    pub top: Vec<Pin>,
    pub bottom: Vec<Pin>,
}

/// Gap pins above the bar and restock pins below it, dropping any pin that
/// would crowd one already placed.
pub fn runway_pins(r: &Runway, now: DateTime<Utc>) -> Pins {
    let at = |frac: f32| {
        now + Duration::seconds((f64::from(frac) * hours(CYCLE) * 3600.).round() as i64)
    };
    let mut pins = Pins::default();
    for (i, s) in r.segments.iter().filter(|s| s.blocked).enumerate() {
        let label = match i {
            0 if s.start_frac <= 0.001 => "Out now".into(),
            0 => format!("Out {}", compact(at(s.start_frac) - now)),
            _ => {
                let span = at(s.end_frac) - at(s.start_frac);
                let rounded = Duration::hours(hours(span).round().max(1.) as i64);
                let open = if s.end_frac >= 1. { "+" } else { "" };
                format!("{}{open} gap", compact(rounded))
            }
        };
        let center = ((s.start_frac + s.end_frac) / 2.).clamp(0.09, 0.91);
        let pin = Pin::new(center, label, Tone::Bad);
        if pin.clear_of(&pins.top, 0.24) {
            pins.top.push(pin);
        }
    }
    let back = r.ticks.iter().position(|t| t.ends_gap);
    if let Some(t) = back.map(|i| &r.ticks[i]) {
        let when = t.at.with_timezone(&Local).format("%a %H:%M");
        pins.bottom.push(Pin::new(
            t.frac,
            format!("Back {when} · {}", handle(&t.label)),
            Tone::Good,
        ));
    }
    for (i, t) in r.ticks.iter().enumerate() {
        if Some(i) == back {
            continue;
        }
        let tone = if t.ends_gap { Tone::Good } else { Tone::Quiet };
        let pin = Pin::new(t.frac, format!("{} resets", handle(&t.label)), tone);
        if pin.clear_of(&pins.bottom, 0.30) {
            pins.bottom.push(pin);
        }
    }
    pins.bottom.sort_by(|a, b| a.frac.total_cmp(&b.frac));
    pins
}

pub fn pin_row(pins: Vec<Pin>) -> Div {
    div().relative().h(px(20.)).children(
        pins.into_iter()
            .map(|p| anchored(p.frac, p.align, chip(p.label, p.tone).whitespace_nowrap())),
    )
}

/// The 7-day stack: usable time, hatched blackouts, and restock ticks.
pub fn runway_timeline_bar(r: &Runway) -> impl IntoElement {
    let usable = if matches!(r.outcome, Outcome::OutNow { .. } | Outcome::GapAhead { .. }) {
        VIOLET
    } else {
        GREEN
    };
    let segments = r.segments.clone();
    let ticks: Vec<_> = r.ticks.iter().map(|t| (t.frac, t.ends_gap)).collect();
    div().h(px(14.)).child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let (top, height, radius) = (bounds.origin.y + px(2.), px(10.), px(5.));
                let track =
                    Bounds::new(point(bounds.origin.x, top), size(bounds.size.width, height));
                window.paint_quad(fill(track, paint(LINE)).corner_radii(radius));
                for s in &segments {
                    let (left_end, right_end) = (s.start_frac <= 0., s.end_frac >= 1.);
                    let round = |end: bool| if end { radius } else { px(0.) };
                    let x0 = bounds.origin.x + px(s.start_frac * w);
                    let x1 = bounds.origin.x + px(s.end_frac * w);
                    let span = Bounds::new(point(x0, top), size(x1 - x0, height));
                    let corners = Corners {
                        top_left: round(left_end),
                        bottom_left: round(left_end),
                        top_right: round(right_end),
                        bottom_right: round(right_end),
                    };
                    if !s.blocked {
                        window.paint_quad(fill(span, paint(usable)).corner_radii(corners));
                        continue;
                    }
                    window.paint_quad(fill(span, tint(RED, 0.25)).corner_radii(corners));
                    let (h0, h1) = (x0 + round(left_end), x1 - round(right_end));
                    if h1 <= h0 {
                        continue;
                    }
                    let clip = Bounds::new(point(h0, top), size(h1 - h0, height));
                    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        let mut hatch = PathBuilder::stroke(px(2.));
                        let mut x = h0 - height;
                        while x < h1 {
                            hatch.move_to(point(x, top + height));
                            hatch.line_to(point(x + height, top));
                            x += px(6.);
                        }
                        if let Ok(hatch) = hatch.build() {
                            window.paint_path(hatch, paint(RED));
                        }
                    });
                }
                for &(frac, ends_gap) in &ticks {
                    let x = bounds.origin.x + px(frac.clamp(0.005, 0.995) * w);
                    let color = if ends_gap {
                        paint(GREEN)
                    } else {
                        tint(INK, 0.6)
                    };
                    window.paint_quad(
                        fill(
                            Bounds::new(point(x - px(1.), bounds.origin.y), size(px(2.), px(14.))),
                            color,
                        )
                        .corner_radii(px(1.)),
                    );
                }
            },
        )
        .size_full(),
    )
}

#[cfg(test)]
mod tests {
    use super::{Align, BurnDown, CYCLE, Pin, Pins, compact, handle, runway_pins};
    use crate::runway::{Outcome, RestockTick, Runway, Segment};
    use crate::ui::Tone;
    use crate::worker::Provider;
    use crate::worker::QuotaPoint;
    use chrono::TimeZone;
    use chrono::{DateTime, Duration, Utc};

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 0).unwrap()
    }

    fn ago(h: f64) -> DateTime<Utc> {
        now() - Duration::seconds((h * 3600.) as i64)
    }

    fn reading(
        account: &str,
        pool: &str,
        h_ago: f64,
        used: f64,
        resets_at: DateTime<Utc>,
    ) -> QuotaPoint {
        QuotaPoint {
            at: ago(h_ago),
            provider: "claude".into(),
            pool: pool.into(),
            account: account.into(),
            used_percent: used,
            resets_at,
        }
    }

    #[test]
    fn burn_down_plots_this_cycle_of_this_series_and_projects_recent_pace() {
        let reset = now() + Duration::hours(84);
        let history = [
            reading("work.json", "", 60., 10., reset),
            reading("work.json", "", 20., 30., reset),
            reading("work.json", "", 10., 35., reset),
            reading("work.json", "", 0.5, 40., reset),
            reading("work.json", "", 100., 90., reset - CYCLE),
            reading("work.json", "", 30., 50., reset + Duration::hours(3)),
            reading("other.json", "", 30., 70., reset),
            reading("work.json", "Opus", 30., 70., reset),
        ];
        let burn = BurnDown::new(&history, "work.json", "", 59., reset, now());
        assert_eq!(burn.now_frac, 0.5);
        let at = |h: f64| ((84. - h) / 168.) as f32;
        assert_eq!(
            burn.actual,
            [
                (0., 100.),
                (at(60.), 90.),
                (at(20.), 70.),
                (at(10.), 65.),
                (at(0.5), 60.),
                (0.5, 59.),
            ]
        );
        // The last day burned 10% over 19.5h.
        let per_hour = 10. / 19.5;
        assert!((burn.projected_unused_pct - (59. - per_hour * 84.)).abs() < 1e-9);
    }

    #[test]
    fn burn_down_without_history_uses_the_cycle_average_and_clamps_the_waste() {
        let reset = now() + Duration::hours(84);
        let cold = BurnDown::new(&[], "work.json", "", 80., reset, now());
        assert_eq!(cold.actual, [(0., 100.), (0.5, 80.)]);
        assert!((cold.projected_unused_pct - 60.).abs() < 1e-9);

        let idle = BurnDown::new(&[], "work.json", "", 100., reset, now());
        assert_eq!(idle.projected_unused_pct, 100.);

        let spent = BurnDown::new(&[], "work.json", "", 20., reset, now());
        assert_eq!(spent.projected_unused_pct, 0.);

        let fresh = BurnDown::new(&[], "work.json", "", 99., now() + CYCLE, now());
        assert_eq!(fresh.now_frac, 0.02);
        assert!((fresh.projected_unused_pct - 0.).abs() < 1e-9);
    }

    #[test]
    fn handles_drop_the_domain_and_cap_the_length() {
        assert_eq!(handle("dev@example.com"), "dev@");
        assert_eq!(handle("a-very-long-local-part@x.io"), "a-very-long-@");
        assert_eq!(handle("Imported gateway key"), "Imported gat");
        assert_eq!(handle("night"), "night");
    }

    #[test]
    fn compact_spans_keep_two_units() {
        let cases = [
            (Duration::seconds(30), "<1m"),
            (Duration::minutes(475), "7h55m"),
            (Duration::hours(19), "19h"),
            (Duration::days(2), "2d"),
            (
                Duration::days(2) + Duration::hours(4) + Duration::minutes(9),
                "2d4h",
            ),
            (Duration::hours(-3), "<1m"),
        ];
        for (span, text) in cases {
            assert_eq!(compact(span), text);
        }
    }

    fn frac(h: f64) -> f32 {
        (h / 168.) as f32
    }

    fn segment(from: f64, to: f64, blocked: bool) -> Segment {
        Segment {
            start_frac: frac(from),
            end_frac: frac(to),
            blocked,
        }
    }

    fn tick(h: f64, label: &str, ends_gap: bool) -> RestockTick {
        RestockTick {
            at: now() + Duration::seconds((h * 3600.) as i64),
            frac: frac(h),
            label: label.into(),
            ends_gap,
        }
    }

    fn runway(segments: Vec<Segment>, ticks: Vec<RestockTick>) -> Runway {
        Runway {
            provider: Provider::Codex,
            pool: String::new(),
            stacked_count: 3,
            known_count: 3,
            unknown_count: 0,
            total_remaining_pct: 20.,
            banked_resets: 0,
            pace: None,
            outcome: Outcome::Unchecked,
            segments,
            ticks,
            click_key: None,
        }
    }

    fn labels(pins: &[Pin]) -> Vec<&str> {
        pins.iter().map(|p| p.label.as_str()).collect()
    }

    /// Every pin stays inside the bar and clear of its row's neighbours.
    fn assert_laid_out(pins: &Pins) {
        for row in [&pins.top, &pins.bottom] {
            for (i, a) in row.iter().enumerate() {
                let (a0, a1) = a.extent();
                assert!(a0 >= 0. && a1 <= 1., "{a:?} overflows");
                for b in &row[i + 1..] {
                    let (b0, b1) = b.extent();
                    assert!(a1 <= b0 || b1 <= a0, "{a:?} overlaps {b:?}");
                }
            }
        }
    }

    #[test]
    fn a_gap_ahead_pins_its_start_and_the_restock_that_ends_it() {
        let r = runway(
            vec![
                segment(0., 7.92, false),
                segment(7.92, 55.92, true),
                segment(55.92, 168., false),
            ],
            vec![
                tick(55.92, "dev@example.com", true),
                tick(130., "night@example.com", false),
            ],
        );
        let pins = runway_pins(&r, now());
        assert_eq!(labels(&pins.top), ["Out 7h55m"]);
        assert_eq!(pins.top[0].tone, Tone::Bad);
        let back = &pins.bottom[0].label;
        assert!(
            back.starts_with("Back ") && back.ends_with(" · dev@"),
            "{back}"
        );
        assert_eq!(labels(&pins.bottom)[1], "night@ resets");
        assert_eq!(
            pins.bottom
                .iter()
                .map(|p| (p.tone, p.align))
                .collect::<Vec<_>>(),
            [(Tone::Good, Align::Center), (Tone::Quiet, Align::Center)]
        );
        assert_laid_out(&pins);
    }

    #[test]
    fn crowded_gaps_and_restocks_keep_the_first_pin() {
        let r = runway(
            vec![
                segment(0., 20., true),
                segment(20., 30., false),
                segment(30., 40., true),
                segment(40., 100., false),
                segment(100., 148., true),
                segment(148., 168., false),
            ],
            vec![
                tick(20., "amy@example.com", true),
                tick(26., "bo@example.com", false),
                tick(40., "cy@example.com", true),
                tick(148., "dee@example.com", true),
            ],
        );
        let pins = runway_pins(&r, now());
        assert_eq!(labels(&pins.top), ["Out now", "2d gap"]);
        assert_eq!(labels(&pins.bottom)[1..], ["dee@ resets"]);
        assert!(pins.bottom[0].label.ends_with(" · amy@"));
        assert_laid_out(&pins);
    }

    #[test]
    fn pins_near_the_edges_align_inward() {
        let r = runway(
            vec![segment(0., 160., false), segment(160., 168., true)],
            vec![
                tick(2., "early@example.com", false),
                tick(166., "late@example.com", false),
            ],
        );
        let pins = runway_pins(&r, now());
        assert_eq!(labels(&pins.top), ["Out 6d16h"]);
        assert_eq!(pins.top[0].align, Align::Right);
        assert_eq!(pins.top[0].frac, 0.91);
        assert_eq!(
            pins.bottom.iter().map(|p| p.align).collect::<Vec<_>>(),
            [Align::Left, Align::Right]
        );
        assert_laid_out(&pins);
    }

    #[test]
    fn a_covered_stack_has_no_gap_pins_and_names_its_resets() {
        let r = runway(
            vec![segment(0., 168., false)],
            vec![
                tick(40., "work@example.com", false),
                tick(120., "personal@example.com", false),
            ],
        );
        let pins = runway_pins(&r, now());
        assert!(pins.top.is_empty());
        assert_eq!(labels(&pins.bottom), ["work@ resets", "personal@ resets"]);
        assert!(pins.bottom.iter().all(|p| p.tone == Tone::Quiet));
        assert_laid_out(&pins);
    }

    #[test]
    fn a_gap_cut_off_by_the_week_reads_as_open_ended() {
        let r = runway(
            vec![
                segment(0., 10., true),
                segment(10., 100., false),
                segment(100., 168., true),
            ],
            vec![tick(10., "a@x.io", true)],
        );
        assert_eq!(
            labels(&runway_pins(&r, now()).top),
            ["Out now", "2d20h+ gap"]
        );
    }
}
