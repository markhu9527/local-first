//! Local First 共享核心库，独立于桌面运行时。

pub mod discovery;
pub mod identity;
pub mod transfer;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
