//! GPU 纹理登记表：兜底回收被 eframe 丢弃的 `textures_delta.free`。
//!
//! 背景（egui-wgpu 0.34.3 实测源码）：
//! - `TextureHandle` drop 只把 id 放进 `TextureManager` 的 delta.free，
//!   真正销毁 GPU 纹理要等某个可见视口的 `paint_and_update_textures`
//!   执行到末尾的 `free_texture`。
//! - 该函数在 surface 获取失败（Timeout/Occluded/Lost 等）时提前 return，
//!   整帧 delta（含 free）被丢弃；egui 侧元数据已删除，无法重发。
//! - 隐藏视口的 pass 根本不调用 paint，free 同样被整包丢弃。
//!
//! 因此所有纹理句柄的 drop 点都必须先登记 id；根视口 `logic()` 每 pass
//! 调用 [`sweep`]，直接在 wgpu `Renderer` 里确认并销毁残留纹理。
//! 这条路径不依赖任何视口 paint 成功，托盘隐藏时同样生效。
//! paint 正常 free 时 sweep 只是空转（`Renderer::texture` 返回 None）。

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use eframe::egui;

/// 已 drop、等待确认销毁的纹理 id。
fn pending() -> &'static Mutex<HashSet<egui::TextureId>> {
    static PENDING: OnceLock<Mutex<HashSet<egui::TextureId>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 登记一个即将 drop 的纹理句柄（在 drop 之前调用，取其 id）。
pub fn track(handle: &egui::TextureHandle) {
    pending().lock().unwrap().insert(handle.id());
}

/// 登记一组即将 drop 的纹理句柄。
pub fn track_many<'a>(handles: impl Iterator<Item = &'a egui::TextureHandle>) {
    let mut pending = pending().lock().unwrap();
    for handle in handles {
        pending.insert(handle.id());
    }
}

/// 返回登记表的可变借用（供批量登记 id 的调用方使用）。
pub fn pending_ids() -> std::sync::MutexGuard<'static, HashSet<egui::TextureId>> {
    pending().lock().unwrap()
}

/// 在根视口每 pass 调用：销毁仍残留在 GPU 上的已释放纹理。
///
/// 必须在 `logic()` 开头调用：`logic()` 在 `ui()` 之前运行，上一 pass
/// 的纹理增量已由 paint 消费完毕，本 pass 的新 delta 尚未产生，
/// sweep 不会误伤正在上传或正在绘制的纹理。
pub fn sweep(frame: &eframe::Frame) {
    let mut pending = pending().lock().unwrap();
    if pending.is_empty() {
        return;
    }
    let Some(state) = frame.wgpu_render_state() else {
        // 非 wgpu 渲染器（如测试）：无 GPU 残留可清，直接丢弃登记，
        // 避免登记表无限增长。
        pending.clear();
        return;
    };
    let mut renderer = state.renderer.write();
    // 两种情况都移除登记：纹理还在 GPU 上则当场销毁；已不在则说明
    // 正常 paint 已 free 过（或从未上传成功），无需再追踪。
    pending.retain(|id| {
        if renderer.texture(id).is_some() {
            renderer.free_texture(id);
        }
        false
    });
}
