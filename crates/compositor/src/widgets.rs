//! The pieces a window is drawn and pressed as: the decorated window, its
//! frame, and the bar under it.

pub mod bar;
pub mod decorated_window;
pub mod frame;

pub use decorated_window::{cell_size, cells, off_origin, pixels, to_position, DecoratedWindow, WindowState};
