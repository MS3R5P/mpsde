// Line icons on a 16-point grid, drawn with egui shapes (1.5 pt strokes), so no SVG crate is needed.
// The coordinates match the icon set in the design canvas.

use crate::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2};
use std::f32::consts::PI;

// the design's whole set, also the ones no pane uses yet
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
    Run,
    Halt,
    StepInto,
    StepOver,
    Reset,
    RunToCursor,
    Build,
    Debug,
    Program,
    Connect,
    Disconnect,
    Settings,
    ChevronRight,
    ChevronDown,
    Search,
    Rescan,
    Close,
    Eye,
    Warning,
    Error,
    Info,
    Bolt,
    Check,
    Ring,
    ExecArrow,
    Folder,
    FolderOpen,
    File,
    FileCode,
    Plus,
    Trash,
    Branch,
    Worktree,
    Lock,
    Stash,
    ArrowUp,
    ArrowDown,
}

enum P {
    Line(Vec<(f32, f32)>),
    Closed(Vec<(f32, f32)>),
    Fill(Vec<(f32, f32)>),
    Ring(f32, f32, f32),
    Dot(f32, f32, f32),
    // centre, radius, from angle, to angle (radians, screen coordinates: y grows down)
    Arc(f32, f32, f32, f32, f32),
}

fn arc_points(cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> Vec<(f32, f32)> {
    let n = ((a1 - a0).abs() * r * 1.5).ceil().max(6.0) as usize;
    (0..=n).map(|i| {
        let a = a0 + (a1 - a0) * i as f32 / n as f32;
        (cx + r * a.cos(), cy + r * a.sin())
    }).collect()
}

fn parts(icon: Icon) -> Vec<P> {
    use P::*;
    let dot_low = Dot(8.0, 13.0, 1.1);
    match icon {
        Icon::Run => vec![Closed(vec![(5.0, 3.5), (12.0, 8.0), (5.0, 12.5)])],
        Icon::Halt => vec![Line(vec![(5.5, 3.5), (5.5, 12.5)]), Line(vec![(10.5, 3.5), (10.5, 12.5)])],
        Icon::StepInto => vec![Line(vec![(8.0, 2.0), (8.0, 8.5)]), Line(vec![(5.0, 6.0), (8.0, 9.0), (11.0, 6.0)]), dot_low],
        Icon::StepOver => vec![Arc(8.0, 10.0, 5.0, PI, 2.0 * PI - 0.4993), Line(vec![(13.0, 4.5), (13.0, 8.0), (9.5, 8.0)]), dot_low],
        Icon::Reset => vec![Arc(8.0, 8.0, 4.5, PI, -0.75 * PI), Line(vec![(3.5, 2.5), (3.5, 5.5), (6.5, 5.5)])],
        Icon::RunToCursor => vec![Line(vec![(2.5, 8.0), (10.5, 8.0)]), Line(vec![(7.5, 5.0), (10.5, 8.0), (7.5, 11.0)]), Line(vec![(13.5, 3.0), (13.5, 13.0)])],
        Icon::Build => vec![Line(vec![(2.5, 13.5), (8.0, 8.0)]), Closed(vec![(6.5, 5.5), (9.5, 2.5), (13.5, 6.5), (10.5, 9.5)])],
        Icon::Debug => vec![Line(vec![(3.0, 3.5), (3.0, 12.5)]), Closed(vec![(6.0, 3.5), (13.0, 8.0), (6.0, 12.5)])],
        Icon::Program => vec![
            Closed(vec![(4.5, 7.5), (11.5, 7.5), (11.5, 12.5), (4.5, 12.5)]),
            Line(vec![(6.0, 12.5), (6.0, 14.0)]),
            Line(vec![(8.0, 12.5), (8.0, 14.0)]),
            Line(vec![(10.0, 12.5), (10.0, 14.0)]),
            Line(vec![(8.0, 1.5), (8.0, 5.5)]),
            Line(vec![(6.0, 3.5), (8.0, 5.5), (10.0, 3.5)]),
        ],
        Icon::Connect | Icon::Disconnect => {
            let mut body = vec![(4.5, 5.5), (11.5, 5.5), (11.5, 8.0)];
            body.extend(arc_points(8.0, 8.0, 3.5, 0.0, PI));
            body.push((4.5, 5.5));
            let mut v = vec![Line(vec![(6.0, 2.0), (6.0, 5.5)]), Line(vec![(10.0, 2.0), (10.0, 5.5)]), Line(body), Line(vec![(8.0, 11.5), (8.0, 14.0)])];
            if icon == Icon::Disconnect {
                v.push(Line(vec![(2.0, 2.0), (14.0, 14.0)]));
            }
            v
        }
        Icon::Settings => vec![Line(vec![(2.0, 4.5), (14.0, 4.5)]), Line(vec![(2.0, 11.5), (14.0, 11.5)]), Line(vec![(5.5, 2.5), (5.5, 6.5)]), Line(vec![(10.5, 9.5), (10.5, 13.5)])],
        Icon::ChevronRight => vec![Line(vec![(6.0, 4.0), (10.0, 8.0), (6.0, 12.0)])],
        Icon::ChevronDown => vec![Line(vec![(4.0, 6.0), (8.0, 10.0), (12.0, 6.0)])],
        Icon::Search => vec![Ring(7.0, 7.0, 4.5), Line(vec![(10.5, 10.5), (14.0, 14.0)])],
        Icon::Rescan => vec![Arc(8.0, 8.0, 5.0, 0.0, 2.0 * PI - 0.799), Line(vec![(13.0, 2.0), (13.0, 5.0), (10.0, 5.0)])],
        Icon::Close => vec![Line(vec![(4.0, 4.0), (12.0, 12.0)]), Line(vec![(12.0, 4.0), (4.0, 12.0)])],
        Icon::Eye => {
            let mut lens: Vec<(f32, f32)> = (0..=16).map(|i| {
                let t = i as f32 / 16.0;
                (1.5 + 13.0 * t, 8.0 - 4.5 * (PI * t).sin())
            }).collect();
            lens.extend((1..16).rev().map(|i| {
                let t = i as f32 / 16.0;
                (1.5 + 13.0 * t, 8.0 + 4.5 * (PI * t).sin())
            }));
            vec![Closed(lens), Ring(8.0, 8.0, 2.0)]
        }
        Icon::Warning => vec![Closed(vec![(8.0, 2.0), (14.5, 14.0), (1.5, 14.0)]), Line(vec![(8.0, 6.5), (8.0, 10.0)]), Dot(8.0, 12.0, 0.9)],
        Icon::Error => vec![Ring(8.0, 8.0, 6.5), Line(vec![(5.5, 5.5), (10.5, 10.5)]), Line(vec![(10.5, 5.5), (5.5, 10.5)])],
        Icon::Info => vec![Ring(8.0, 8.0, 6.5), Line(vec![(8.0, 7.0), (8.0, 11.5)]), Dot(8.0, 5.0, 0.9)],
        Icon::Bolt => vec![Fill(vec![(9.0, 1.5), (3.5, 9.0), (7.5, 9.0), (7.0, 14.5), (12.5, 7.0), (8.5, 7.0)])],
        Icon::Check => vec![Line(vec![(3.0, 8.5), (6.0, 11.5), (13.0, 4.5)])],
        Icon::Ring => vec![Ring(8.0, 8.0, 4.5)],
        Icon::ExecArrow => vec![Fill(vec![(2.0, 4.5), (9.0, 4.5), (13.5, 8.0), (9.0, 11.5), (2.0, 11.5)])],
        Icon::Folder => vec![Closed(vec![(1.5, 3.0), (6.5, 3.0), (8.0, 4.5), (14.5, 4.5), (14.5, 13.0), (1.5, 13.0)])],
        Icon::FolderOpen => vec![Line(vec![(1.5, 13.0), (1.5, 3.0), (6.5, 3.0), (8.0, 4.5), (13.5, 4.5), (13.5, 7.0)]), Closed(vec![(1.5, 13.0), (3.5, 7.0), (14.5, 7.0), (12.5, 13.0)])],
        Icon::File => vec![Closed(vec![(3.5, 1.5), (9.5, 1.5), (12.5, 4.5), (12.5, 14.5), (3.5, 14.5)]), Line(vec![(9.5, 1.5), (9.5, 4.5), (12.5, 4.5)])],
        Icon::FileCode => vec![
            Closed(vec![(3.5, 1.5), (9.5, 1.5), (12.5, 4.5), (12.5, 14.5), (3.5, 14.5)]),
            Line(vec![(9.5, 1.5), (9.5, 4.5), (12.5, 4.5)]),
            Line(vec![(6.5, 8.0), (5.0, 9.75), (6.5, 11.5)]),
            Line(vec![(9.5, 8.0), (11.0, 9.75), (9.5, 11.5)]),
        ],
        Icon::Trash => vec![
            Line(vec![(2.5, 4.0), (13.5, 4.0)]),
            Line(vec![(6.0, 4.0), (6.0, 2.5), (10.0, 2.5), (10.0, 4.0)]),
            Line(vec![(4.0, 4.0), (4.7, 13.5), (11.3, 13.5), (12.0, 4.0)]),
        ],
        Icon::Branch => {
            let mut bend = vec![(4.5, 9.0)];
            bend.extend([(5.2, 8.3), (6.5, 8.0), (9.5, 8.0), (10.8, 7.6), (11.5, 6.5), (11.5, 5.8)]);
            vec![Ring(4.5, 3.8, 1.8), Ring(4.5, 12.2, 1.8), Ring(11.5, 4.0, 1.8), Line(vec![(4.5, 5.6), (4.5, 10.4)]), Line(bend)]
        }
        Icon::Lock => vec![Closed(vec![(3.0, 7.2), (13.0, 7.2), (13.0, 13.8), (3.0, 13.8)]), Line(vec![(5.2, 7.2), (5.2, 5.0)]), Arc(8.0, 5.0, 2.8, PI, 2.0 * PI), Line(vec![(10.8, 5.0), (10.8, 7.2)])],
        Icon::Worktree => vec![
            Line(vec![(3.0, 2.0), (3.0, 12.0), (7.5, 12.0)]),
            Line(vec![(3.0, 5.5), (7.5, 5.5)]),
            Closed(vec![(7.5, 3.5), (13.5, 3.5), (13.5, 7.5), (7.5, 7.5)]),
            Closed(vec![(7.5, 10.0), (13.5, 10.0), (13.5, 14.0), (7.5, 14.0)]),
        ],
        // a drawer with something put in it
        Icon::Stash => vec![
            Line(vec![(2.5, 8.5), (2.5, 13.5), (13.5, 13.5), (13.5, 8.5)]),
            Line(vec![(2.5, 8.5), (5.5, 8.5), (6.5, 10.5), (9.5, 10.5), (10.5, 8.5), (13.5, 8.5)]),
            Line(vec![(8.0, 2.0), (8.0, 7.5)]),
            Line(vec![(5.8, 5.4), (8.0, 7.6), (10.2, 5.4)]),
        ],
        Icon::ArrowUp => vec![Line(vec![(8.0, 13.0), (8.0, 3.5)]), Line(vec![(4.0, 7.5), (8.0, 3.5), (12.0, 7.5)])],
        Icon::ArrowDown => vec![Line(vec![(8.0, 3.0), (8.0, 12.5)]), Line(vec![(4.0, 8.5), (8.0, 12.5), (12.0, 8.5)])],
        Icon::Plus => vec![Line(vec![(8.0, 3.0), (8.0, 13.0)]), Line(vec![(3.0, 8.0), (13.0, 8.0)])],
    }
}

// Draw `icon` filling `rect` (square; 16 points is the native size).
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let s = rect.width().min(rect.height()) / 16.0;
    let o = rect.center() - crate::egui::vec2(8.0 * s, 8.0 * s);
    let at = |(x, y): (f32, f32)| -> Pos2 { pos2(o.x + x * s, o.y + y * s) };
    let stroke = Stroke::new(1.5 * s.max(0.75), color);
    for part in parts(icon) {
        match part {
            P::Line(pts) => {
                p.add(Shape::line(pts.into_iter().map(at).collect(), stroke));
            }
            P::Closed(pts) => {
                p.add(Shape::closed_line(pts.into_iter().map(at).collect(), stroke));
            }
            P::Fill(pts) => {
                p.add(Shape::convex_polygon(pts.into_iter().map(at).collect(), color, Stroke::NONE));
            }
            P::Ring(x, y, r) => {
                p.circle_stroke(at((x, y)), r * s, stroke);
            }
            P::Dot(x, y, r) => {
                p.circle_filled(at((x, y)), r * s, color);
            }
            P::Arc(x, y, r, a0, a1) => {
                p.add(Shape::line(arc_points(x, y, r, a0, a1).into_iter().map(at).collect(), stroke));
            }
        }
    }
}

// The same icon, filled where the design fills it (Run).
pub fn paint_filled(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    if icon == Icon::Run {
        let s = rect.width().min(rect.height()) / 16.0;
        let o = rect.center() - crate::egui::vec2(8.0 * s, 8.0 * s);
        let pts = [(5.0, 3.5), (12.0, 8.0), (5.0, 12.5)].iter().map(|(x, y)| pos2(o.x + x * s, o.y + y * s)).collect();
        p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
    } else {
        paint(p, rect, icon, color);
    }
}
