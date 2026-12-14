//! Local First 共享核心库，独立于桌面运行时。

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
