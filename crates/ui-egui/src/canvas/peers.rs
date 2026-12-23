//! Other people's pointers and selections in a shared document.

use craft::behavior::CanvasView;
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, pos2, vec2};

use crate::VectorcraftApp;

/// Another person's pointer and selection in a shared document.
#[derive(Clone, Debug)]
pub struct PeerCursor {
    /// The document's `uid`.
    pub doc: u64,
    /// In document coordinates; `None` while their pointer is off the canvas.
    pub at: Option<[f64; 2]>,
    pub selected: Vec<vectorcraft_doc::NodeId>,
    pub name: String,
    pub color: Option<Color32>,
}

/// Draws those in the document at `index`, over the art.
pub(super) fn show(app: &VectorcraftApp, p: &Painter, view: &CanvasView, index: usize) {
    if app.peer_cursors.is_empty() {
        return;
    }
    let Some(st) = app.session.documents().get(index) else { return };
    for peer in app.peer_cursors.iter().filter(|c| c.doc == st.uid) {
        let color = peer.color.unwrap_or(Color32::from_rgb(0x7a, 0x4d, 0xd8));
        for id in &peer.selected {
            let Some(b) = st.doc.bounds_of(&[*id], false) else { continue };
            let corners = [(b.x0, b.y0), (b.x1, b.y1)].map(|(x, y)| view.to_screen(craft_geom::Point::new(x, y)));
            p.rect_stroke(Rect::from_two_pos(corners[0], corners[1]).expand(2.0), 0.0, Stroke::new(1.5, color), StrokeKind::Outside);
        }
        if let Some([x, y]) = peer.at {
            let at = view.to_screen(craft_geom::Point::new(x, y));
            if view.rect.contains(at) {
                pointer(p, at, color, &peer.name);
            }
        }
    }
}

fn pointer(p: &Painter, at: Pos2, color: Color32, name: &str) {
    let arrow = [at, at + vec2(0.0, 16.0), at + vec2(11.0, 11.0)];
    p.add(Shape::convex_polygon(arrow.to_vec(), color, Stroke::new(1.0, Color32::WHITE)));
    if name.is_empty() {
        return;
    }
    let ink = ink_on(color);
    let galley = p.layout_no_wrap(name.to_string(), egui::FontId::proportional(11.0), ink);
    let tag = Rect::from_min_size(pos2(at.x + 12.0, at.y + 14.0), galley.size() + vec2(8.0, 4.0));
    p.rect_filled(tag, 3.0, color);
    p.galley(tag.min + vec2(4.0, 2.0), galley, ink);
}

/// Black or white, whichever reads better on `color`.
fn ink_on(color: Color32) -> Color32 {
    let light = 0.299 * f32::from(color.r()) + 0.587 * f32::from(color.g()) + 0.114 * f32::from(color.b());
    if light > 150.0 { Color32::BLACK } else { Color32::WHITE }
}
