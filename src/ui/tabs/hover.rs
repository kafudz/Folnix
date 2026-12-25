//! Rounded background cards behind the item under the pointer and the
//! folder a drag would drop into.

use super::*;

const RADIUS: f64 = 10.0;

fn rounded_rect(cr: &gtk::cairo::Context, rect: &gdk::Rectangle) {
    use std::f64::consts::{FRAC_PI_2, PI};
    let (x, y) = (f64::from(rect.x()), f64::from(rect.y()));
    let (w, h) = (f64::from(rect.width()), f64::from(rect.height()));
    let r = RADIUS.min(w / 2.0).min(h / 2.0);
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
    cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
    cr.arc(x + r, y + r, r, PI, PI + FRAC_PI_2);
    cr.close_path();
}

fn theme_color(
    widget: &impl IsA<gtk::Widget>,
    name: &str,
    fallback: (f64, f64, f64),
) -> (f64, f64, f64) {
    widget
        .style_context()
        .lookup_color(name)
        .map(|c| (c.red(), c.green(), c.blue()))
        .unwrap_or(fallback)
}

fn paint_card(
    cr: &gtk::cairo::Context,
    rect: &gdk::Rectangle,
    color: (f64, f64, f64),
    fill: f64,
    border: f64,
) {
    rounded_rect(cr, rect);
    cr.set_source_rgba(color.0, color.1, color.2, fill);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(color.0, color.1, color.2, border);
    cr.set_line_width(if border > 0.3 { 2.0 } else { 1.0 });
    let _ = cr.stroke();
}

/// Pointer position in widget coordinates, if it is over `widget`.
fn pointer_in(widget: &impl IsA<gtk::Widget>) -> Option<(i32, i32)> {
    let widget = widget.as_ref();
    let window = widget.window()?;
    let pointer = widget.display().default_seat()?.pointer()?;
    let (under, x, y, _) = window.device_position(&pointer);
    // A menu or dialog over the view means nothing is hovered.
    let _ = under;
    let (at_window, _, _) = pointer.window_at_position();
    let over_us = at_window.is_some_and(|w| w.toplevel() == window.toplevel());
    let allocation = widget.allocation();
    let (x, y) = if widget.has_window() {
        (x, y)
    } else {
        (x - allocation.x(), y - allocation.y())
    };
    (over_us && x >= 0 && y >= 0 && x < allocation.width() && y < allocation.height())
        .then_some((x, y))
}

impl BrowserPage {
    pub(crate) fn setup_hover_cards(&self) {
        self.setup_icon_cards();
        self.setup_list_cards();
    }

    fn icon_path_under_pointer(&self) -> Option<TreePath> {
        let (x, y) = pointer_in(&self.icon_view)?;
        let (x, y) = self.icon_view.convert_widget_to_bin_window_coords(x, y);
        self.icon_view.path_at_pos(x, y)
    }

    fn setup_icon_cards(&self) {
        self.icon_view
            .add_events(gdk::EventMask::POINTER_MOTION_MASK | gdk::EventMask::LEAVE_NOTIFY_MASK);
        self.icon_view.connect_motion_notify_event(|view, _| {
            view.queue_draw();
            glib::Propagation::Proceed
        });
        self.icon_view.connect_leave_notify_event(|view, _| {
            view.queue_draw();
            glib::Propagation::Proceed
        });
        // Runs before GtkIconView paints its items, so the card is behind.
        let this = self.clone();
        self.icon_view.connect_draw(move |view, cr| {
            let drop = this
                .drag_hover
                .borrow()
                .as_ref()
                .filter(|hover| hover.is_icon_view)
                .map(|hover| hover.tree_path.clone());
            let cell = |path: &TreePath| view.cell_rect(path, None::<&gtk::CellRenderer>);
            if let Some(path) = this.icon_path_under_pointer() {
                if Some(&path) != drop.as_ref() {
                    if let Some(rect) = cell(&path) {
                        let color = theme_color(view, "theme_fg_color", (0.5, 0.5, 0.5));
                        paint_card(cr, &rect, color, 0.07, 0.10);
                    }
                }
            }
            if let Some(rect) = drop.as_ref().and_then(cell) {
                let color = theme_color(view, "theme_selected_bg_color", (0.2, 0.5, 0.9));
                paint_card(cr, &rect, color, 0.22, 0.9);
            }
            glib::Propagation::Proceed
        });
    }

    /// The list view's hover row is styled in CSS; only the drop target
    /// is painted here, translucently over the row.
    fn setup_list_cards(&self) {
        let this = self.clone();
        self.list_view.connect_local("draw", true, move |values| {
            let cr = values.get(1)?.get::<gtk::cairo::Context>().ok()?;
            let path = this
                .drag_hover
                .borrow()
                .as_ref()
                .filter(|hover| !hover.is_icon_view)
                .map(|hover| hover.tree_path.clone());
            if let Some(path) = path {
                let row = this
                    .list_view
                    .background_area(Some(&path), None::<&TreeViewColumn>);
                let (_, y) = this
                    .list_view
                    .convert_bin_window_to_widget_coords(0, row.y());
                let width = this.list_view.allocation().width();
                let rect = gdk::Rectangle::new(2, y + 1, width - 4, row.height() - 2);
                let color =
                    theme_color(&this.list_view, "theme_selected_bg_color", (0.2, 0.5, 0.9));
                paint_card(&cr, &rect, color, 0.18, 0.9);
            }
            Some(false.to_value())
        });
    }
}
