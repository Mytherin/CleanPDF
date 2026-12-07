//! The pages, in a column that scrolls (both ways when zoomed in), each
//! drawn at the size it's shown; or, with no document, a place to open one.

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Vec2};

use super::widgets::paint_texture;
use super::{Action, App, TextSelection, Zoom, MAX_ZOOM, MIN_ZOOM};
use crate::icons::{self, Icon};
use crate::menu;
use crate::render::Page;
use crate::theme::{self, Palette};

/// Around the column, and between pages.
const MARGIN: f32 = 24.0;
const GAP: f32 = 16.0;
/// Over selected text.
const SELECTION: Color32 = Color32::from_rgba_premultiplied(0x00, 0x3D, 0x80, 0x50);

pub fn show(app: &mut App, ctx: &egui::Context, p: &Palette) {
    egui::CentralPanel::default().frame(egui::Frame::none().fill(p.canvas)).show(ctx, |ui| {
        if app.doc.is_none() {
            if empty(ui, p) {
                app.run(ctx, Action::Open);
            }
            return;
        }
        pages(app, ui, p);
    });
}

fn pages(app: &mut App, ui: &mut egui::Ui, p: &Palette) {
    let doc = app.doc.as_ref().unwrap();
    let n = doc.len();
    let sizes: Vec<Vec2> = (0..n).map(|i| doc.page_size(i)).collect();
    let widest = sizes.iter().fold(1.0f32, |w, s| w.max(s.x));
    let avail = ui.available_size();
    // (Room for the scroll bar, so fitting doesn't make it scroll across.)
    let bar = ui.spacing().scroll.allocated_width();
    let scale = match app.zoom {
        Zoom::FitWidth => ((avail.x - 2.0 * MARGIN - bar) / widest).clamp(MIN_ZOOM, MAX_ZOOM),
        Zoom::Scale(s) => s,
    };
    app.scale = scale;
    let mut tops = Vec::with_capacity(n);
    let mut y = MARGIN;
    for s in &sizes {
        tops.push(y);
        y += s.y * scale + GAP;
    }
    let height = y - GAP + MARGIN;
    let width = widest * scale + 2.0 * MARGIN;

    let mut area = egui::ScrollArea::both().id_salt(("pages", doc.id)).drag_to_scroll(false).auto_shrink([false, false]);
    let mut placed = false;
    if let Some(i) = app.scroll_to.take().filter(|&i| i < n) {
        area = area.vertical_scroll_offset(tops[i] - GAP / 2.0);
        app.current = i;
        placed = true;
    } else if let Some((i, f)) = app.keep_center.take().filter(|&(i, _)| i < n) {
        let y = tops[i] + f * sizes[i].y * scale - avail.y / 2.0;
        area = area.vertical_scroll_offset(y.max(0.0)).horizontal_scroll_offset(((width - avail.x) / 2.0).max(0.0));
        placed = true;
    }

    let mut clicked = None;
    let mut copy = false;
    let ppp = ui.ctx().pixels_per_point();
    let (doc_id, pages, source_sizes, bytes) = (doc.id, doc.pages.clone(), &doc.sizes, &doc.bytes);
    if app.text_selection.as_ref().is_some_and(|s| s.doc != doc_id || s.pages != pages) {
        app.text_selection = None;
        app.selecting_text = false;
    }
    let renderer = &mut app.renderer;
    let text = &mut app.text;
    let selection = &mut app.text_selection;
    let selecting = &mut app.selecting_text;
    let out = area.show_viewport(ui, |ui, viewport| {
        let content_w = width.max(viewport.width());
        ui.set_min_size(Vec2::new(content_w, height));
        let origin = ui.max_rect().min;
        let first = tops.partition_point(|&t| t < viewport.min.y).saturating_sub(1);
        // The pages shown, and where.
        let mut shown: Vec<(usize, Rect)> = Vec::new();
        for i in first..n {
            if tops[i] > viewport.max.y {
                break;
            }
            let size = sizes[i] * scale;
            let rect = Rect::from_min_size(Pos2::new(origin.x + (content_w - size.x) / 2.0, origin.y + tops[i]), size);
            shown.push((i, rect));
            let shadow = egui::epaint::Shadow { offset: Vec2::new(0.0, 1.0), blur: 8.0, spread: 0.0, color: p.shadow };
            ui.painter().add(shadow.as_shape(rect, 0.0));
            ui.painter().rect_filled(rect, 0.0, Color32::WHITE);
            let page = pages[i];
            let source = source_sizes[page.source];
            match renderer.page(doc_id, page.source, source, source.y * scale * ppp, false) {
                Page::Drawn(tex) => paint_texture(ui.painter(), rect, tex, page.rotation, Color32::WHITE),
                Page::Pending => {}
                Page::Failed => {
                    let text = "This page couldn't be shown.";
                    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, theme::font(12.0), Color32::GRAY);
                }
            }
            if let Some(sel) = selection.as_ref().filter(|s| s.touches(i)) {
                let page_text = text.page(doc_id, bytes, page.source);
                if let Some((from, to)) = sel.on_page(i, page_text.chars.len()) {
                    for r in page_text.highlight(from, to) {
                        let r = Rect::from_two_pos(to_screen(rect, source, page.rotation, r.min), to_screen(rect, source, page.rotation, r.max));
                        ui.painter().rect_filled(r, 1.0, SELECTION);
                    }
                }
            }
            if p.dark {
                ui.painter().rect_stroke(rect, 0.0, egui::Stroke::new(1.0_f32, p.page_edge));
            }
        }

        // Selecting text: dragging across it, or double- (a word) or
        // triple-clicking (a line). A click elsewhere selects the page.
        let view = ui.clip_rect();
        let resp = ui.interact(view, ui.id().with("pages-pointer"), Sense::click_and_drag());
        // The page nearest a point, and the point on it (in its own
        // points, unturned).
        let on_page = |pos: Pos2| {
            let &(i, rect) = shown.iter().min_by(|a, b| a.1.distance_sq_to_pos(pos).total_cmp(&b.1.distance_sq_to_pos(pos)))?;
            let page = pages[i];
            Some((i, page.source, rect, to_page(rect, source_sizes[page.source], page.rotation, pos)))
        };
        let press = ui.input(|i| i.pointer.press_origin());
        let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
        if resp.drag_started_by(egui::PointerButton::Primary) {
            *selection = None;
            if let Some((i, source, _, at)) = press.and_then(on_page) {
                if let Some(c) = text.page(doc_id, bytes, source).caret_at(at) {
                    *selection = Some(TextSelection::new(doc_id, pages.clone(), (i, c), (i, c)));
                    *selecting = true;
                }
            }
        }
        if *selecting && resp.dragged_by(egui::PointerButton::Primary) {
            if let (Some(pos), Some(sel)) = (pointer, selection.as_mut()) {
                if let Some((i, source, _, at)) = on_page(pos) {
                    let page_text = text.page(doc_id, bytes, source);
                    let c = page_text.caret_at(at).unwrap_or(if i < sel.anchor.0 { page_text.chars.len() } else { 0 });
                    sel.focus = (i, c);
                }
                // Dragging past the top or bottom scrolls.
                let over = if pos.y < view.top() { view.top() - pos.y } else { (view.bottom() - pos.y).min(0.0) };
                if over != 0.0 {
                    ui.scroll_with_delta(Vec2::new(0.0, over.clamp(-60.0, 60.0) * 0.4));
                    ui.ctx().request_repaint();
                }
            }
        }
        if resp.drag_stopped() {
            *selecting = false;
        }
        if resp.clicked() || resp.double_clicked() || resp.triple_clicked() {
            *selection = None;
            if let Some((i, source, rect, at)) = pointer.and_then(on_page) {
                if rect.contains(pointer.unwrap()) {
                    clicked = Some(i);
                }
                let page_text = text.page(doc_id, bytes, source);
                if let Some(c) = page_text.caret_at(at).filter(|_| page_text.is_over_text(at)) {
                    let range = if resp.triple_clicked() {
                        Some(page_text.line_at(c))
                    } else if resp.double_clicked() {
                        Some(page_text.word_at(c))
                    } else {
                        None
                    };
                    if let Some((from, to)) = range {
                        *selection = Some(TextSelection::new(doc_id, pages.clone(), (i, from), (i, to)));
                    }
                }
            }
        }
        // An I-beam over text.
        let over_text = resp.hovered()
            && resp.hover_pos().and_then(on_page).is_some_and(|(_, source, rect, at)| {
                rect.contains(resp.hover_pos().unwrap()) && text.page(doc_id, bytes, source).is_over_text(at)
            });
        if *selecting || over_text {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        }
        // A right-click: a menu to copy the selected text.
        let has_text = selection.as_ref().is_some_and(|s| !s.is_empty());
        resp.context_menu(|ui| {
            menu::begin(ui, 160.0);
            if menu::item("Copy").shortcut(cmd_key!("C")).enabled(has_text).show(ui) {
                copy = true;
            }
        });
    });
    if copy {
        app.run(ui.ctx(), Action::Copy);
    }

    // Ctrl + the wheel, or a pinch, zooms.
    let zoom = ui.input(|i| i.zoom_delta());
    if zoom != 1.0 && out.inner_rect.contains(ui.input(|i| i.pointer.hover_pos()).unwrap_or(Pos2::new(-1.0, -1.0))) {
        app.zoom_by(zoom);
    }
    if let Some(i) = clicked {
        app.select_only(i);
        app.reveal_thumb = Some(i);
    }

    // Which page is in view: the one taking up most of it.
    let offset = out.state.offset.y;
    let view_h = out.inner_rect.height();
    let center = offset + view_h / 2.0;
    let at = tops.partition_point(|&t| t <= center).saturating_sub(1);
    app.view_center = (at, ((center - tops[at]) / (sizes[at].y * scale)).clamp(0.0, 1.0));
    if placed {
        app.placed_at = Some(offset);
    } else if app.placed_at.is_some_and(|o| (o - offset).abs() > 0.5) {
        app.placed_at = None;
    }
    if app.placed_at.is_none() {
        let visible = |i: usize| (tops[i] + sizes[i].y * scale).min(offset + view_h) - tops[i].max(offset);
        let first = tops.partition_point(|&t| t < offset).saturating_sub(1);
        let best = (first..n).take_while(|&i| tops[i] < offset + view_h).max_by(|&a, &b| visible(a).total_cmp(&visible(b)).then(b.cmp(&a)));
        if let Some(best) = best.filter(|&b| b != app.current) {
            app.current = best;
            // Scrolling to another page selects it, as in Preview, unless
            // several pages are selected.
            if app.selection.len() <= 1 {
                app.select_only(best);
                app.reveal_thumb = Some(best);
            }
        }
    }
}

/// With no document: an invitation to open one. Whether Open was clicked.
fn empty(ui: &mut egui::Ui, p: &Palette) -> bool {
    let r = ui.max_rect();
    let c = r.center();
    icons::paint(ui.painter(), Icon::Doc, Rect::from_center_size(c - Vec2::new(0.0, 70.0), Vec2::splat(56.0)), p.tertiary);
    ui.painter().text(c - Vec2::new(0.0, 22.0), egui::Align2::CENTER_CENTER, "No PDF Open", theme::bold_font(17.0), p.text);
    ui.painter().text(c + Vec2::new(0.0, 2.0), egui::Align2::CENTER_CENTER, "Open a PDF, or drop one here.", theme::font(13.0), p.secondary);
    let button = Rect::from_center_size(c + Vec2::new(0.0, 40.0), Vec2::new(110.0, 30.0));
    let b = egui::Button::new(egui::RichText::new("Open…").color(Color32::WHITE)).fill(theme::BLUE).rounding(15.0);
    ui.put(button, b).clicked()
}

/// The size a page of `source` size is shown at (in points) turned by
/// `rotation`.
fn turned(source: Vec2, rotation: u16) -> Vec2 {
    if rotation % 180 == 90 {
        Vec2::new(source.y, source.x)
    } else {
        source
    }
}

/// Point `p` of a page (`source` points in size, unturned) on the screen,
/// the page being shown in `rect` turned clockwise by `rotation`.
fn to_screen(rect: Rect, source: Vec2, rotation: u16, p: Pos2) -> Pos2 {
    let (w, h) = (source.x, source.y);
    let q = match rotation % 360 {
        90 => Vec2::new(h - p.y, p.x),
        180 => Vec2::new(w - p.x, h - p.y),
        270 => Vec2::new(p.y, w - p.x),
        _ => p.to_vec2(),
    };
    rect.min + q * (rect.size() / turned(source, rotation))
}

/// The point of the page at screen point `s` ([`to_screen`]'s inverse).
fn to_page(rect: Rect, source: Vec2, rotation: u16, s: Pos2) -> Pos2 {
    let (w, h) = (source.x, source.y);
    let q = (s - rect.min) / (rect.size() / turned(source, rotation));
    match rotation % 360 {
        90 => Pos2::new(q.y, h - q.x),
        180 => Pos2::new(w - q.x, h - q.y),
        270 => Pos2::new(w - q.y, q.x),
        _ => q.to_pos2(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_points_turn_with_the_page() {
        let source = Vec2::new(100.0, 200.0);
        let p = Pos2::new(10.0, 30.0);
        for rotation in [0, 90, 180, 270] {
            let rect = Rect::from_min_size(Pos2::new(50.0, 60.0), turned(source, rotation) * 2.0);
            let s = to_screen(rect, source, rotation, p);
            assert!(rect.contains(s));
            assert!((to_page(rect, source, rotation, s) - p).length() < 1e-3, "{rotation}");
        }
        // Turned clockwise, the page's top left is at the screen's top right.
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(200.0, 100.0));
        assert_eq!(to_screen(rect, source, 90, Pos2::ZERO), Pos2::new(200.0, 0.0));
    }
}
