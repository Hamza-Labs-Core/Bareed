//! Profile-scoped display choices. The existing auto-read switch remains authoritative.
use crate::Desktop;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    layout: i32,
    reader_first: bool,
    width: i32,
    density: i32,
    avatars: bool,
    lines: i32,
    seconds: i32,
    on_change: bool,
    text: i32,
    app_density: i32,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            layout: 0,
            reader_first: false,
            width: 324,
            density: 1,
            avatars: true,
            lines: 1,
            seconds: 0,
            on_change: false,
            text: 100,
            app_density: 1,
        }
    }
}

impl Preferences {
    pub fn capture(ui: &Desktop) -> Self {
        Self {
            layout: ui.get_reading_layout(),
            reader_first: ui.get_reader_first(),
            width: ui.get_list_width(),
            density: ui.get_row_density(),
            avatars: ui.get_list_avatars(),
            lines: ui.get_preview_lines(),
            seconds: ui.get_read_seconds(),
            on_change: ui.get_read_on_change(),
            text: ui.get_text_percent(),
            app_density: ui.get_app_density(),
        }
    }

    pub fn apply(&self, ui: &Desktop) {
        ui.set_reader_first(self.reader_first);
        ui.set_reading_layout(self.layout.clamp(0, 2));
        ui.set_list_width(self.width.clamp(280, 640));
        ui.set_row_density(self.density.clamp(0, 2));
        ui.set_list_avatars(self.avatars);
        ui.set_preview_lines(self.lines.clamp(0, 3));
        ui.set_read_seconds(self.seconds.clamp(0, 300));
        ui.set_read_on_change(self.on_change);
        ui.set_text_percent(self.text.clamp(100, 200));
        ui.set_app_density(self.app_density.clamp(0, 2));
    }
}
