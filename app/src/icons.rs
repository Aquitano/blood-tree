//! The few glyphs the window uses, drawn on a 16 point grid.

use rune::Icon;

macro_rules! icons {
    ($($id:ident $name:literal $body:literal)*) => {
        $(pub static $id: Icon = Icon { name: concat!("bt-", $name), view: 16.0, body: $body };)*
    };
}

icons! {
    FOLDER "folder" r#"<path d="M2 4.4a.9.9 0 0 1 .9-.9h3.2l1.5 1.6h5.5a.9.9 0 0 1 .9.9v5.6a.9.9 0 0 1-.9.9H2.9a.9.9 0 0 1-.9-.9Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/>"#
    SEARCH "search" r#"<circle cx="7" cy="7" r="4" stroke="currentColor" stroke-width="1.3" fill="none"/><path d="M10 10l3.4 3.4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/>"#
    DRIVE "drive" r#"<path d="M3.2 3.5h9.6l1.7 5.6v3.4h-13V9.1Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/><path d="M1.7 9.2h12.6" stroke="currentColor" stroke-width="1.2"/><circle cx="12" cy="10.9" r=".8" fill="currentColor"/>"#
    REFRESH "refresh" r#"<path d="M13 8a5 5 0 1 1-1.6-3.7M13 2.2v2.9h-2.9" stroke="currentColor" stroke-width="1.3" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
    DOWN "down" r#"<path d="M4.5 6.5L8 10l3.5-3.5" stroke="currentColor" stroke-width="1.3" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
    UP "up" r#"<path d="M8 13V3.5M3.8 7.6L8 3.4l4.2 4.2" stroke="currentColor" stroke-width="1.3" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
    MORE "more" r#"<circle cx="3.5" cy="8" r="1.3" fill="currentColor"/><circle cx="8" cy="8" r="1.3" fill="currentColor"/><circle cx="12.5" cy="8" r="1.3" fill="currentColor"/>"#
}
