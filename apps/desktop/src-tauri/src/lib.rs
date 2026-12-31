//! LinkCast 桌面端库入口

pub mod commands;
pub mod decode;
pub mod downlink;
pub mod engine;
pub mod environment;
pub mod net;
pub mod onboarding;
pub mod output;
pub mod pipeline;
pub mod probe;
pub mod reconnect;
pub mod render;
pub mod qr;
pub mod server;
pub mod session;
pub mod settings;
pub mod single_instance;
pub mod speaker;
pub mod state;

pub use state::{AppEvent, AppState};
