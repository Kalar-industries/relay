use crate::{
    Relay,
    ui::*,
    worker::{Activity, Sample, Snapshot},
};
use chrono::{DateTime, Local, Utc};
use gpui::{prelude::*, *};
use std::time::Instant;

const ROWS: usize = 4;
const WIDTH: f32 = 0.26;
const STEP: f32 = (1. - WIDTH) / 2.;
const HEIGHT: f32 = 262.;

#[derive(Clone, Copy, PartialEq)]
enum Target<'a> {
    Client(&'static str),
    Model(&'a str),
    Account(&'a str),
    Other,
}

#[derive(Default)]
struct Count {
    total: usize,
    failures: usize,
}

impl Count {
    fn record(&mut self, s: &Sample) {
        self.total += 1;
        self.failures += usize::from(s.failed);
    }
    fn summary(&self) -> String {
        if self.total == 0 {
            return "No attempts".into();
        }
        format!(
            "{} · {:.0}% success",
            self.total,
            100. * (self.total - self.failures) as f64 / self.total as f64
        )
    }
}

struct Node<'a> {
    target: Target<'a>,
    count: Count,
}

#[derive(Clone, Copy)]
struct Lane {
    stage: usize,
    from: usize,
    to: usize,
    latest: DateTime<Utc>,
    failed: bool,
}

#[derive(Default)]
struct Topology<'a> {
    columns: [Vec<Node<'a>>; 3],
    lanes: Vec<Lane>,
    count: Count,
}

impl<'a> Topology<'a> {
    fn recent(activity: &'a Activity, now: DateTime<Utc>) -> Self {
        let mut map = Self::default();
        for s in activity
            .samples
            .iter()
            .rev()
            .filter(|s| s.at <= now && s.at > now - chrono::Duration::seconds(60))
        {
            let targets = [
                Target::Client(s.client.label()),
                Target::Model(&s.model),
                Target::Account(&s.auth_index),
            ];
            let mut rows = [0; 3];
            map.count.record(s);
            for (i, target) in targets.into_iter().enumerate() {
                let col = &mut map.columns[i];
                let index = col
                    .iter()
                    .position(|n| n.target == target)
                    .unwrap_or_else(|| {
                        if col.len() == ROWS {
                            col[ROWS - 1].target = Target::Other;
                        } else {
                            col.push(Node {
                                target,
                                count: Count::default(),
                            });
                        }
                        col.len() - 1
                    });
                col[index].count.record(s);
                rows[i] = index;
            }
            for stage in 0..2 {
                let (from, to) = (rows[stage], rows[stage + 1]);
                if !map
                    .lanes
                    .iter()
                    .any(|l| l.stage == stage && l.from == from && l.to == to)
                {
                    map.lanes.push(Lane {
                        stage,
                        from,
                        to,
                        latest: s.at,
                        failed: s.failed,
                    });
                }
            }
        }
        map
    }

    fn view(
        self,
        state: &Snapshot,
        now: DateTime<Utc>,
        pulse: Option<(DateTime<Utc>, Instant)>,
    ) -> Div {
        let sizes = self.columns.each_ref().map(Vec::len);
        let mut plane = div()
            .relative()
            .w_full()
            .h(px(HEIGHT))
            .flex_shrink_0()
            .child(lanes(self.lanes, sizes, pulse));
        for (stage, col) in self.columns.into_iter().enumerate() {
            for (index, node) in col.into_iter().enumerate() {
                let (name, icon, timer) = match node.target {
                    Target::Client(name) => (
                        name.to_owned(),
                        match name {
                            "Claude Code" => "Claude",
                            "Codex" => "Codex",
                            _ => "Live routing",
                        },
                        None,
                    ),
                    Target::Model(name) => (name.to_owned(), "Models", None),
                    Target::Account(id) => {
                        let timer = state
                            .activity
                            .identity(id)
                            .and_then(|a| a.active(now).min_by_key(|c| c.retry_at));
                        (state.route_name(id), "Accounts", timer)
                    }
                    Target::Other => ("Other".into(), "plus", None),
                };
                let color = if timer.is_some() {
                    AMBER
                } else if node.count.failures > 0 {
                    RED
                } else {
                    GREEN
                };
                let text = timer.map_or_else(
                    || node.count.summary(),
                    |c| {
                        format!(
                            "{} · {} {}",
                            node.count.total,
                            if c.account_wide() { "All" } else { "Model" },
                            c.remaining(now)
                        )
                    },
                );
                plane = plane.child(
                    row()
                        .absolute()
                        .left(relative(stage as f32 * STEP))
                        .top(px(center(stage, index, sizes) - 24.))
                        .w(relative(WIDTH))
                        .h(px(48.))
                        .p(px(5.))
                        .gap(px(7.))
                        .bg(paint(SURFACE))
                        .rounded(px(11.))
                        .border_1()
                        .border_color(paint(LINE))
                        .child(
                            row()
                                .justify_center()
                                .size(px(32.))
                                .flex_shrink_0()
                                .rounded(px(8.))
                                .bg(paint(SOFT))
                                .child(glyph(icon, color)),
                        )
                        .child(
                            stack()
                                .min_w_0()
                                .flex_1()
                                .child(bold(name, 12., INK).truncate())
                                .child(label(text, 11., color).truncate()),
                        ),
                );
            }
        }
        stack()
            .child(
                row().justify_between().children(
                    ["Client", "Model", "Account"]
                        .map(|name| bold(name, 12., MUTED).w(relative(WIDTH))),
                ),
            )
            .child(plane)
    }
}

fn center(stage: usize, index: usize, sizes: [usize; 3]) -> f32 {
    HEIGHT / 2. + (index as f32 - (sizes[stage] as f32 - 1.) / 2.) * 60. + [10., -8., 10.][stage]
}

fn lanes(
    edges: Vec<Lane>,
    sizes: [usize; 3],
    pulse: Option<(DateTime<Utc>, Instant)>,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let w = f32::from(bounds.size.width);
            let pos = |x: f32, y: f32| bounds.origin + point(px(x * w), px(y));
            for edge in edges {
                let x = edge.stage as f32 * STEP + WIDTH;
                let end = x + STEP - WIDTH;
                let mid = (x + end) / 2.;
                let y = center(edge.stage, edge.from, sizes);
                let dest = center(edge.stage + 1, edge.to, sizes);
                let color = if edge.failed { RED } else { GREEN };
                let mut path = PathBuilder::stroke(px(1.6));
                path.move_to(pos(x, y));
                path.cubic_bezier_to(pos(end, dest), pos(mid, y), pos(mid, dest));
                if let Ok(path) = path.build() {
                    let mut stroke = paint(color);
                    stroke.a = 0.42;
                    window.paint_path(path, stroke);
                }
                if let Some((after, start)) = pulse
                    && edge.latest > after
                {
                    let t = start.elapsed().as_secs_f32() / 0.72 - edge.stage as f32;
                    if t < 1. {
                        window.request_animation_frame()
                    }
                    if (0. ..1.).contains(&t) {
                        let u = 1. - t;
                        let head = pos(
                            u * u * u * x + 3. * u * t * mid + t * t * t * end,
                            y + (dest - y) * t * t * (3. - 2. * t),
                        );
                        window.paint_quad(
                            fill(
                                Bounds::new(head - point(px(3.), px(3.)), size(px(6.), px(6.))),
                                paint(color),
                            )
                            .corner_radii(px(3.)),
                        );
                    }
                }
            }
        },
    )
    .absolute()
    .size_full()
}

impl Relay {
    pub fn routing_view(&self, cx: &Context<Self>) -> Div {
        let paused = self.paused.is_some();
        let (state, now) = self
            .paused
            .as_ref()
            .map_or((&self.state, Utc::now()), |(s, t)| (s, *t));
        let activity = &state.activity;
        let fresh = state.running && activity.fresh(now);
        let map = Topology::recent(activity, now);
        let status = if paused {
            "Paused"
        } else if !state.running {
            "Stopped"
        } else if fresh {
            "Live"
        } else {
            "Unavailable"
        };
        let mut top = stack().gap(px(14.)).p(px(16.)).child(
            row()
                .flex_wrap()
                .child(
                    div()
                        .size(px(8.))
                        .rounded_full()
                        .bg(paint(if fresh && !paused { GREEN } else { TRACK })),
                )
                .child(bold(status, 14., INK))
                .child(div().flex_1())
                .when(fresh, |d| {
                    d.child(label(
                        format!("{} attempts · 60s", map.count.total),
                        13.,
                        INK,
                    ))
                })
                .when(fresh && map.count.total > 0, |d| {
                    d.child(chip(
                        format!(
                            "{:.1}% success",
                            100. * (map.count.total - map.count.failures) as f64
                                / map.count.total as f64
                        ),
                        if map.count.failures == 0 {
                            Tone::Good
                        } else {
                            Tone::Quiet
                        },
                    ))
                })
                .child(button(
                    "pause",
                    if paused { "Resume" } else { "Pause" },
                    "",
                    fresh || paused,
                    |v, _, cx| {
                        v.paused = if v.paused.is_some() {
                            None
                        } else {
                            Some((v.state.clone(), Utc::now()))
                        };
                        cx.notify()
                    },
                    cx,
                )),
        );
        if !fresh {
            top = top.child(label(
                if !state.running {
                    "Start the proxy in Settings to see requests.".into()
                } else {
                    state
                        .activity_error
                        .clone()
                        .unwrap_or_else(|| "Waiting for a current routing snapshot.".into())
                },
                13.,
                MUTED,
            ));
        } else {
            if map.count.total == 0 {
                top = top.child(
                    label("No completed requests in the last minute.", 13., MUTED).py(px(28.)),
                );
            } else {
                top = top.child(map.view(state, now, if paused { None } else { self.pulse }));
            }
            if activity.accounts.iter().any(|a| a.cooldowns.is_none()) {
                top = top.child(label("Some cooldowns are unavailable.", 12., MUTED));
            }
            top = top.child(cooldown_list(state, now, activity.accounts.iter()));
        }
        let mut body = stack()
            .gap(px(16.))
            .flex_shrink_0()
            .child(panel().child(top));
        if !activity.samples.is_empty() {
            body = body.child(
                panel().child(
                    section()
                        .child(
                            row()
                                .flex_wrap()
                                .child(bold("Recent attempts", 15., INK))
                                .child(div().flex_1())
                                .child(label(activity.stats(None), 12., MUTED)),
                        )
                        .child(label(activity.scope(), 12., MUTED))
                        .child(label(
                            "Local time · includes retries · client family or API endpoint",
                            12.,
                            MUTED,
                        ))
                        .children(activity.samples.iter().rev().take(12).map(|s| {
                            row()
                                .child(
                                    label(
                                        s.at.with_timezone(&Local).format("%H:%M:%S").to_string(),
                                        12.,
                                        MUTED,
                                    )
                                    .font_family("Menlo"),
                                )
                                .child(label(s.client.label(), 12., INK).flex_1().truncate())
                                .child(label(s.model.clone(), 12., VIOLET).flex_1().truncate())
                                .child(
                                    label(state.route_name(&s.auth_index), 12., INK)
                                        .flex_1()
                                        .truncate(),
                                )
                                .child(if s.failed {
                                    chip("Failed", Tone::Bad)
                                } else {
                                    chip("Success", Tone::Good)
                                })
                        })),
                ),
            );
        }
        body
    }
}

pub fn cooldown_list<'a>(
    state: &Snapshot,
    now: DateTime<Utc>,
    accounts: impl Iterator<Item = &'a crate::worker::Identity>,
) -> Div {
    stack().gap(px(5.)).children(accounts.flat_map(|a| {
        a.active(now).map(move |c| {
            label(
                format!("{} · {}", state.route_name(&a.auth_index), c.detail(now)),
                12.,
                AMBER,
            )
        })
    }))
}

#[cfg(test)]
mod tests {
    use super::{Activity, Target, Topology, Utc};
    use chrono::Duration;
    use serde_json::json;

    #[test]
    fn map_preserves_counts_and_bounds_connections_in_the_last_minute() {
        let now = Utc::now();
        let mut activity = Activity::default();
        for i in (-1..=60).rev() {
            activity.samples.push(
                serde_json::from_value(json!({
                    "auth_index":format!("key-{i}"),
                    "model":format!("model-{i}"),
                    "at":(now-Duration::seconds(i)).to_rfc3339(),
                    "failed":i%2==0,"tokens":7,
                    "client":if i==0{"Codex"}else{"arbitrary raw value"}
                }))
                .unwrap(),
            );
        }
        let map = Topology::recent(&activity, now);
        assert_eq!(map.count.summary(), "60 · 50% success");
        assert!(matches!(map.columns[0][0].target, Target::Client("Codex")));
        assert!(matches!(
            map.columns[0][1].target,
            Target::Client("Unknown")
        ));
        assert_eq!(map.columns[2].len(), 4);
        assert_eq!(map.columns[1][3].count.total, 57);
        assert!(matches!(map.columns[2][3].target, Target::Other));
        assert_eq!(map.lanes.len(), 8);
        assert_eq!(map.lanes[0].latest, now);
        assert!(map.lanes[0].failed);
        assert_eq!(
            Topology::recent(&activity, now + Duration::seconds(62))
                .count
                .total,
            0
        );
    }
}
