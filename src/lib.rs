//! Anything library: the index, the query parser, settings, the search window and the
//! app state. Shared by the `anything` app binary and the `anything-watch` root helper.

pub mod app;
pub mod autostart;
pub mod hotkey;
pub mod icons;
pub mod index;
pub mod query;
pub mod settings;
pub mod text_input;
pub mod ui;
pub mod watch;

pub use app::{
    cache_path, rescan_if_stale, rescan_or_queue, start_rescan, APP_ID, APP_NAME, Msg, Shared,
    RESCAN_INTERVAL, STALE_AFTER,
};