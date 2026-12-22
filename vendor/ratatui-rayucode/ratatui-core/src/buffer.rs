#![warn(missing_docs)]
//! A module for the [`Buffer`] and [`Cell`] types.

mod assert;
mod buffer;
mod cell;

pub use buffer::Buffer;
pub use cell::Cell;
// ratatui-rayucode: lets text be wrapped with room for the slide.
pub use crate::slide::{lost_columns, set_letters_fill_columns, sliding_columns};
