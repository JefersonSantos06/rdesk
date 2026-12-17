//! The Mesa page: where the computers of a keyboard-and-mouse group stand around this one,
//! dragged into place, and the group started, changed or stopped.

use egui::{Align2, FontId, Rect, Sense, Stroke, StrokeKind, Vec2, vec2};
use rdesk_common::config::format_host_id;
use rdesk_common::{t, tf};

use super::extend::{PLACEHOLDER, Saved, SavedPlace};
use crate::extend::geometry::HostId;
use crate::ui;

/// How close (in screen pixels of the arrangement) an edge comes before it sticks to another.
pub(super) const SNAP: i32 = 40;

/// The canvas, in points.
const CANVAS: Vec2 = vec2(880.0, 340.0);

/// Where a box dropped at `moving` (x, y, w, h) settles among `others`: each of its edges
/// within [`SNAP`] of another box's edge (the opposite one, or the same one) sticks to it,
/// across and along independently, the nearest first.
pub(super) fn snap(others: &[(i32, i32, i32, i32)], moving: (i32, i32, i32, i32)) -> (i32, i32) {
    let (x, y, w, h) = moving;
    let pick = |at: i32, len: i32, spans: &mut dyn Iterator<Item = (i32, i32)>| {
        spans
            .flat_map(|(o, olen)| [o + olen, o - len, o, o + olen - len])
            .filter(|c| (c - at).abs() <= SNAP)
            .min_by_key(|c| (c - at).abs())
            .unwrap_or(at)
    };
    (pick(x, w, &mut others.iter().map(|o| (o.0, o.2))), pick(y, h, &mut others.iter().map(|o| (o.1, o.3))))
}

/// A computer in the panel.
#[derive(Debug, Clone)]
struct Placed {
    host: HostId,
    name: String,
    x: f32,
    y: f32,
    w: i32,
    h: i32,
}

impl Placed {
    fn rect(&self) -> (i32, i32, i32, i32) {
        (self.x.round() as i32, self.y.round() as i32, self.w, self.h)
    }
}

/// What the person asked of the panel.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Action {
    Start(Saved),
    /// A computer moved while the group runs.
    Replan(Saved),
    Stop,
    /// The computer that plays the group's sound was chosen (`None`: nobody).
    Listen(Option<HostId>),
    /// Ask the system for the permissions this computer's keyboard and mouse still need.
    Allow,
}

pub(super) struct Panel {
    /// This computer first.
    boxes: Vec<Placed>,
    /// While dragging: the scale and where the plane's (0, 0) is drawn.
    frozen: Option<(f32, egui::Pos2)>,
    /// Why this computer's keyboard and mouse cannot be shared yet (it would only receive).
    pub(super) missing: Option<String>,
    /// The computer marked "Ouvir aqui": the running group's, or the saved one.
    pub(super) listener: Option<HostId>,
    /// Whether `listener` is the running group's.
    following: bool,
}

impl Panel {
    /// This computer (its screens' bounds) and the computers saved around it that may join;
    /// `missing`: why this computer's keyboard and mouse cannot be shared yet.
    pub(super) fn open(
        me: (HostId, String),
        size: (i32, i32),
        saved: &Saved,
        may_join: &[(HostId, String)],
        missing: Option<String>,
    ) -> Self {
        let at = |h: &HostId| saved.place(h);
        let (x, y) = at(&me.0).unwrap_or((0, 0));
        let mut boxes = vec![Placed { host: me.0, name: me.1, x: x as f32, y: y as f32, w: size.0, h: size.1 }];
        for (host, name) in may_join {
            if let Some((x, y)) = at(host) {
                let (w, h) = saved.size(host);
                boxes.push(Placed {
                    host: *host,
                    name: name.clone(),
                    x: x as f32,
                    y: y as f32,
                    w: w as i32,
                    h: h as i32,
                });
            }
        }
        let mut panel = Panel { boxes, frozen: None, missing, listener: None, following: false };
        panel.listener = panel.among_boxes(saved);
        panel
    }

    /// The listener shown, each frame: the running group's (`running`: `Some`, with its
    /// listener), or, with none running, the saved one, read again only when a group just
    /// ended here (what it had stays its own: someone else's group, or a choice it refused).
    pub(super) fn follow(&mut self, running: Option<Option<HostId>>, saved: impl FnOnce() -> Saved) {
        match running {
            Some(listener) => {
                self.listener = listener;
                self.following = true;
            }
            None if self.following => {
                self.following = false;
                self.listener = self.among_boxes(&saved());
            }
            None => {}
        }
    }

    /// `saved`'s listener, if it is one of the boxes (a computer on now).
    fn among_boxes(&self, saved: &Saved) -> Option<HostId> {
        saved.listener().filter(|l| self.boxes.iter().any(|b| b.host == *l))
    }

    /// The arrangement as it stands.
    pub(super) fn saved(&self) -> Saved {
        Saved {
            places: self
                .boxes
                .iter()
                .map(|b| SavedPlace {
                    host: format_host_id(&b.host),
                    x: b.rect().0,
                    y: b.rect().1,
                    w: b.w as u32,
                    h: b.h as u32,
                })
                .collect(),
            listener: self.listener.as_ref().map(format_host_id),
        }
    }

    /// Computers placed besides this one.
    pub(super) fn others(&self) -> usize {
        self.boxes.len() - 1
    }

    fn add(&mut self, host: HostId, name: String) {
        let right = self.boxes.iter().map(|b| b.x as i32 + b.w).max().unwrap_or(0);
        let (w, h) = (PLACEHOLDER.0 as i32, PLACEHOLDER.1 as i32);
        let y = self.boxes[0].y;
        self.boxes.push(Placed { host, name, x: right as f32, y, w, h });
    }

    /// Draws the Mesa page; `running`: the other computers of the group, while it runs.
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        running: Option<&str>,
        may_join: &[(HostId, String)],
        no_sound: &[(HostId, String)],
    ) -> Option<Action> {
        let mut action = None;
        let others = self.others();
        ui::row(
            ui,
            |ui| {
                ui.vertical(|ui| {
                    ui::page_title(
                        ui,
                        t!("Desk", "Mesa"),
                        Some(t!(
                            "One keyboard and mouse for your computers, the pointer crossing at the screen edges",
                            "Um teclado e mouse para os seus computadores, o ponteiro passando pelas bordas da tela"
                        )),
                    );
                });
            },
            |ui| {
                if running.is_some() {
                    if ui::danger(ui, t!("Stop", "Parar")).clicked() {
                        action = Some(Action::Stop);
                    }
                } else {
                    let start = ui.add_enabled_ui(others > 0, |ui| ui::primary(ui, t!("Start", "Começar"))).inner;
                    let start = start.on_disabled_hover_text(t!(
                        "Place another computer first.",
                        "Coloque outro computador primeiro."
                    ));
                    if start.clicked() {
                        action = Some(Action::Start(self.saved()));
                    }
                }
            },
        );
        ui.add_space(ui::space::M);
        let mut moved = false;
        let mut allow = false;
        let mut listen = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            if let Some(names) = running {
                ui::paragraph(
                    ui,
                    &tf!(
                        "On, with {names}. Moving or removing a computer changes the group at once, everywhere.",
                        "Ligada, com {names}. Mover ou tirar um computador muda o grupo na hora, em todos eles."
                    ),
                );
                ui.add_space(ui::space::S);
            }
            ui::paragraph(
                ui,
                t!(
                    "Place the other computers where their screens stand around this one: the pointer crosses to them by those edges. Ctrl+Alt+Esc brings it back here.",
                    "Coloque os outros computadores onde as telas deles ficam em volta deste: o ponteiro passa para eles por essas bordas. Ctrl+Alt+Esc o traz de volta para cá."
                ),
            );
            ui.add_space(ui::space::S);
            moved = self.canvas(ui);
            ui.add_space(ui::space::S);
            if let Some(missing) = &self.missing {
                ui::caption(ui, missing);
                if ui::secondary(ui, t!("Allow…", "Permitir…")).clicked() {
                    allow = true;
                }
                ui.add_space(ui::space::S);
            }
            let mut remove = None;
            for (i, b) in self.boxes.iter().enumerate() {
                ui.horizontal(|ui| {
                    if i == 0 {
                        ui.label(format!("{}{}", b.name, t!(" (this computer)", " (este computador)")));
                    } else {
                        ui.label(&b.name);
                    }
                    let marked = self.listener == Some(b.host);
                    if ui.radio(marked, t!("Listen here", "Ouvir aqui")).clicked() {
                        listen = Some(if marked { None } else { Some(b.host) });
                    }
                    if i > 0 && ui.small_button(t!("Remove", "Tirar")).clicked() {
                        remove = Some(i);
                    }
                });
                if let Some((_, why)) = no_sound.iter().find(|(h, _)| *h == b.host) {
                    ui::caption(ui, &tf!("No sound: {why}", "Sem som: {why}"));
                }
            }
            if let Some(i) = remove {
                if self.listener == Some(self.boxes[i].host) {
                    self.listener = None;
                }
                self.boxes.remove(i);
                moved = true;
            }
            if let Some(at) = listen {
                self.listener = at;
            }
            ui.add_space(ui::space::XS);
            ui::caption(
                ui,
                t!(
                    "The computer marked Listen here plays the sound of all the others while the desk is on. Each one keeps playing its own sound too.",
                    "O computador marcado em Ouvir aqui toca o som de todos os outros enquanto a Mesa está ligada. Cada um continua tocando o próprio som também."
                ),
            );
            ui.add_space(ui::space::S);
            let free: Vec<_> = may_join.iter().filter(|(h, _)| !self.boxes.iter().any(|b| b.host == *h)).collect();
            if free.is_empty() && self.boxes.len() == 1 {
                ui::caption(
                    ui,
                    t!(
                        "None of your computers that are on now lets you use its keyboard and mouse.",
                        "Nenhum dos seus computadores ligados agora deixa você usar o teclado e o mouse dele."
                    ),
                );
            }
            ui.horizontal_wrapped(|ui| {
                for (h, name) in free {
                    if ui::secondary(ui, ui::with_icon(crate::ui::icons::PLUS, name)).clicked() {
                        self.add(*h, name.clone());
                        moved = true;
                    }
                }
            });
        });
        if allow {
            return Some(Action::Allow);
        }
        if let Some(at) = listen {
            return Some(Action::Listen(at));
        }
        if action.is_some() {
            return action;
        }
        (moved && running.is_some()).then(|| Action::Replan(self.saved()))
    }

    /// The boxes, dragged with the mouse; `true` when one was dropped somewhere new.
    fn canvas(&mut self, ui: &mut egui::Ui) -> bool {
        let p = ui::pal(ui);
        let (area, _) = ui.allocate_exact_size(vec2(ui.available_width().min(CANVAS.x), CANVAS.y), Sense::hover());
        ui.painter().rect_filled(area, 6.0, p.bg_alt);
        let (scale, zero) = self.frozen.unwrap_or_else(|| self.fit(area));
        let mut dropped = false;
        let mut dragging = false;
        for i in 0..self.boxes.len() {
            let (x, y, w, h) = self.boxes[i].rect();
            let rect = Rect::from_min_size(zero + vec2(x as f32, y as f32) * scale, vec2(w as f32, h as f32) * scale);
            let id = ui.make_persistent_id(("extend-box", i));
            let resp = ui.interact(rect, id, Sense::drag());
            if resp.dragged() {
                dragging = true;
                let d = resp.drag_delta() / scale;
                self.boxes[i].x += d.x;
                self.boxes[i].y += d.y;
            }
            if resp.drag_stopped() {
                let others: Vec<_> =
                    self.boxes.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, b)| b.rect()).collect();
                let (sx, sy) = snap(&others, self.boxes[i].rect());
                self.boxes[i].x = sx as f32;
                self.boxes[i].y = sy as f32;
                dropped = true;
            }
            let painter = ui.painter_at(area);
            let fill = if i == 0 { p.accent.gamma_multiply(0.25) } else { p.surface };
            let stroke = if i == 0 || resp.hovered() { p.accent } else { p.border };
            painter.rect(rect, 4.0, fill, Stroke::new(1.0, stroke), StrokeKind::Inside);
            let label =
                if i == 0 { tf!("{} (this one)", "{} (este)", self.boxes[i].name) } else { self.boxes[i].name.clone() };
            painter.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(12.0), p.text);
            if resp.hovered() && i > 0 {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
        }
        self.frozen = dragging.then_some((scale, zero));
        dropped
    }

    /// The scale and origin that show every box inside `area`.
    fn fit(&self, area: Rect) -> (f32, egui::Pos2) {
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for b in &self.boxes {
            let (x, y, w, h) = b.rect();
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + w), y1.max(y + h));
        }
        let margin = 24.0;
        let (bw, bh) = ((x1 - x0).max(1) as f32, (y1 - y0).max(1) as f32);
        let scale = ((area.width() - 2.0 * margin) / bw).min((area.height() - 2.0 * margin) / bh).min(0.1);
        let centre = area.center() - vec2(bw, bh) * scale / 2.0;
        (scale, centre - vec2(x0 as f32, y0 as f32) * scale)
    }
}

/// Someone else's group asks for this computer: `Some(true)` to join, `Some(false)` not now.
pub(super) fn invite(ctx: &egui::Context, who: &str, names: &str) -> Option<bool> {
    let r = ui::dialog_with_footer(
        ctx,
        "extend-invite",
        t!("Keyboard-and-mouse group", "Grupo de teclado e mouse"),
        460.0,
        |ui| {
            ui::paragraph(
                ui,
                &tf!(
                    "{who} wants to add this computer to a keyboard-and-mouse group with {names}.",
                    "{who} quer incluir este computador num grupo de teclado e mouse com {names}."
                ),
            );
            ui::caption(
                ui,
                t!(
                    "If you join, what you type here can cross to the computers of the group your account can use, theirs included.",
                    "Se você entrar, o que você digitar aqui pode passar para os computadores do grupo que sua conta pode usar, inclusive os dessa pessoa."
                ),
            );
        },
        |ui| ui::dialog_buttons(ui, t!("Join", "Entrar"), false, &[t!("Not now", "Agora não")]),
    );
    match r.inner.1 {
        Some(ui::DialogButton::Primary) => Some(true),
        Some(ui::DialogButton::Other(_)) => Some(false),
        None => r.closed.then_some(false),
    }
}

/// The Mesa page and the invitation with sample computers.
#[cfg(test)]
pub(super) fn gallery() -> Vec<super::gallery::Screen> {
    use super::gallery::{page, screen, with_sidebar};
    let ids: Vec<HostId> = (1..=4u8).map(|n| [n; 32]).collect();
    let names = ["MacBook Pro de Jeferson Santos", "Casa — Ubuntu 24.04", "Notebook do escritório", "Sala"];
    let may_join: Vec<(HostId, String)> = ids[1..].iter().zip(&names[1..]).map(|(h, n)| (*h, n.to_string())).collect();
    let saved = Saved {
        listener: Some(format_host_id(&ids[0])),
        places: vec![
            SavedPlace { host: format_host_id(&ids[0]), x: 0, y: 0, w: 0, h: 0 },
            SavedPlace { host: format_host_id(&ids[1]), x: 3024, y: 200, w: 0, h: 0 },
            SavedPlace { host: format_host_id(&ids[2]), x: -1920, y: 0, w: 0, h: 0 },
        ],
    };
    vec![
        screen("desk", {
            let (ids, may_join, saved) = (ids.clone(), may_join.clone(), saved.clone());
            move || {
                let mut panel = Panel::open((ids[0], names[0].into()), (3024, 1964), &saved, &may_join, None);
                let may_join = may_join.clone();
                move |ui: &mut egui::Ui| {
                    with_sidebar(ui, super::Page::Desk, |ui| {
                        panel.show(ui, None, &may_join, &[]);
                    })
                }
            }
        }),
        screen("desk-running", move || {
            let mut panel = Panel::open((ids[0], names[0].into()), (3024, 1964), &saved, &may_join, None);
            let may_join = may_join.clone();
            let no_sound = [(ids[1], t!("needs macOS 13", "precisa do macOS 13").to_string())];
            move |ui: &mut egui::Ui| {
                with_sidebar(ui, super::Page::Desk, |ui| {
                    panel.show(ui, Some("Casa — Ubuntu 24.04, Notebook do escritório"), &may_join, &no_sound);
                })
            }
        }),
        screen("desk-permission", move || {
            let ids: Vec<HostId> = (1..=1u8).map(|n| [n; 32]).collect();
            let missing = t!(
                "To share this Mac's keyboard and mouse, allow rdesk in System Settings > Privacy & Security > Accessibility and Input Monitoring, then start again.",
                "Para compartilhar o teclado e o mouse deste Mac, permita o rdesk em Ajustes do Sistema > Privacidade e Segurança > Acessibilidade e Monitoramento de Entrada, e comece de novo."
            );
            let mut panel =
                Panel::open((ids[0], names[0].into()), (3024, 1964), &Saved::default(), &[], Some(missing.into()));
            move |ui: &mut egui::Ui| {
                with_sidebar(ui, super::Page::Desk, |ui| {
                    panel.show(ui, None, &[], &[]);
                })
            }
        }),
        screen("extend-invite", || {
            |ui: &mut egui::Ui| {
                page(ui, |ui| ui::page_title(ui, "Computadores", None));
                invite(ui.ctx(), "Ana Beatriz Carvalho", "Notebook da Ana, Sala de reuniões");
            }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: (i32, i32, i32, i32) = (0, 0, 1920, 1080);

    #[test]
    fn snap_pulls_a_box_onto_its_neighbour() {
        assert_eq!(snap(&[MAIN], (1950, 30, 1280, 720)), (1920, 0));
    }

    #[test]
    fn snap_leaves_a_far_box_alone() {
        assert_eq!(snap(&[MAIN], (2100, 300, 1280, 720)), (2100, 300));
    }

    #[test]
    fn snap_aligns_tops_and_sides_independently() {
        // Its left edge onto the main box's right edge; its height stays.
        assert_eq!(snap(&[MAIN], (1925, 500, 1280, 720)), (1920, 500));
        // Its top onto the main box's bottom; its left stays.
        assert_eq!(snap(&[MAIN], (100, 1100, 800, 600)), (100, 1080));
        // Its right edge onto the main box's left edge, its bottom onto its bottom.
        assert_eq!(snap(&[MAIN], (-1300, 390, 1280, 720)), (-1280, 360));
    }

    /// Three host IDs that read back (real keys): this computer, Casa and Sala.
    fn ids() -> [HostId; 3] {
        let ok = |h: &HostId| rdesk_common::config::parse_host_id(&format_host_id(h)).is_ok();
        let found: Vec<HostId> = (0..=255u8).map(|n| [n; 32]).filter(ok).take(3).collect();
        [found[0], found[1], found[2]]
    }

    fn saved(listener: Option<HostId>) -> Saved {
        Saved {
            listener: listener.as_ref().map(format_host_id),
            places: ids()
                .iter()
                .enumerate()
                .map(|(i, h)| SavedPlace { host: format_host_id(h), x: i as i32 * 1920, y: 0, w: 0, h: 0 })
                .collect(),
        }
    }

    #[test]
    fn the_listener_shown_is_the_running_groups_then_the_saved_one() {
        let [me, casa, sala] = ids();
        // Sala is off now: not a box.
        let mut p = Panel::open((me, "Mac".into()), (1920, 1080), &saved(Some(casa)), &[(casa, "Casa".into())], None);
        assert_eq!(p.listener, Some(casa));
        // Nothing running: the file is not read every frame.
        p.follow(None, || panic!("read with no group having ended"));
        assert_eq!(p.listener, Some(casa));
        // A group (someone else's) runs with its own listener.
        p.follow(Some(Some(me)), || panic!("read while a group runs"));
        assert_eq!(p.listener, Some(me));
        p.follow(Some(None), || panic!("read while a group runs"));
        assert_eq!(p.listener, None);
        // It ends: back to what is saved, not what it had.
        let mut reads = 0;
        p.follow(None, || {
            reads += 1;
            saved(Some(casa))
        });
        assert_eq!((p.listener, reads), (Some(casa), 1));
        p.follow(None, || panic!("read again"));
        // A saved listener that is off now is not shown (nor chosen).
        p.follow(Some(Some(casa)), Saved::default);
        p.follow(None, || saved(Some(sala)));
        assert_eq!(p.listener, None);
    }
}
