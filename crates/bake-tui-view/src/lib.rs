//! Bake's terminal presentation: the draft editor, key bindings, presentation
//! state and its update function, and the Ratatui view of that state.
//!
//! Everything here is pure. Input arrives as [`state::Msg`] values and time as
//! [`state::Msg::Tick`]; [`state::update`] returns the effects the terminal
//! owner performs. This crate does not link a terminal backend, so it cannot
//! change terminal modes, read input, start threads, or read a clock.

pub mod activity;
pub mod agents;
mod card_copy;
pub mod cards;
pub mod codemode;
pub mod completion;
pub mod composer;
pub mod copy;
pub mod crew;
pub mod dialog;
pub mod diff;
pub mod editor;
pub mod frame;
pub mod jobs;
pub mod json;
pub mod keys;
pub mod layout;
pub mod live;
pub mod markdown;
pub mod mention;
pub mod mermaid;
pub mod mode;
pub mod palette;
pub mod paste;
pub mod render;
pub mod runtime;
pub mod selection;
pub mod shell_output;
pub mod state;
pub mod status;
pub mod svg;
pub mod syntax;
pub mod tasks;
pub mod tips;
pub mod transcript;
pub mod visual;
pub mod wheel;
