//! 静态图元层分块离屏缓存（大图性能）。
//!
//! 背景：`render_cad_preview_png_with_blocks` 此前每帧全量重绘全部图元
//! （tiny-skia 描边+抗锯齿），大图（数万图元）下平移拖拽、悬停拾取、
//! 选中/高亮切换都要付全量光栅化代价。本模块把**静态图元层**按世界
//! 坐标分块离屏缓存，视图变换时只合成可见块，动态层（底图、编号徽章、
//! 图块/平法/描量标记、高亮叠加）仍按原逻辑每帧重绘。
//!
//! ## 分块与缩放档位
//! - 世界坐标网格：块边长 `cell = TILE_PX / tier_scale`（世界单位），
//!   块坐标 `(tx, ty) = (floor(wx/cell), floor(wy/cell))`，与视图中心/
//!   画布尺寸无关，平移只改变可见块集合。块像素尺寸恒为
//!   `TILE_PX + 2*TILE_PAD`，不随缩放膨胀（高倍放大时一块只覆盖更小
//!   的世界范围），单块内存有界。
//! - 缩放档位：实际 `scale` 量化到 `tier_scale = 2^(k/16)`
//!   （每倍频程 16 档，档距约 4.4%），块在档位缩放下离屏渲染，合成时按
//!   `ratio = scale/tier_scale ∈ [0.979, 1.022]` 双线性重采样。档内
//!   缩放/平移/悬停/选中/高亮切换全部命中缓存、只做合成；跨档缩放
//!   只重绘可见块（且有包围盒预裁剪，见下），不重绘全图。
//! - 每块四周留 `TILE_PAD` 像素边距（真实邻块内容），合成时用 mask
//!   把每块裁到其屏幕分区内：双线性采样在块边缘能取到邻块像素，
//!   不留接缝；边距区不重复混合半透明图元。
//! - 缺块取包围矩形一次离屏渲染再切片入缓存（而非逐块扫描图元）：
//!   矩形内图元只描一遍，跨块图元的边距内容天然一致。图元包围盒
//!   按内容哈希缓存，离屏渲染先按包围盒裁剪，视口外图元不建路径。
//!
//! ## 缓存键与失效条件（明确清单）
//! - 代际键 = 图元内容哈希（全部图元的类别/图层名/坐标位模式/颜色
//!   索引，FxHash 式 64 位混合）。内容一变整缓存清空、包围盒重算。
//! - 块键 = (样式哈希, 缩放档位, tx, ty)。样式哈希含：全部图层名+
//!   可见性、类别筛选、快速预览开关（抗锯齿/圆弧段数不同）。
//!   样式或档位变化不清空、只是换一组块键，旧块靠 LRU 淘汰
//!   （上限 `MAX_CACHED_TILES` 块，约 43MB；切回旧样式/旧档位
//!   若未被淘汰仍可命中）。
//! - 不入键（动态层，每帧重绘）：高亮图层（压暗叠加+高亮图元重描，
//!   见 `draw_highlight_overlay`）、选中/悬停环、徽章策略、图块排除、
//!   平法/描量标记、图片底图、画布尺寸、平移量。
//! - 缓存为 thread_local：渲染线程独占、无锁；换线程渲染则各一份
//!   （冷启动重绘可见块）。不挂在 `CadDocument` 上，序列化格式不变。
//! - 图元数 < `MIN_PRIMITIVES_FOR_CACHE` 时走原全量直绘（小图直绘
//!   比哈希+合成便宜且像素与旧版完全一致）；scale 非有限正数或块
//!   坐标溢出时同样回退直绘。
//!
//! ## 与全量渲染的像素差异（近似来源）
//! 档内 ratio≠1 时双线性重采样带来轻微柔化（线宽误差 ≤2.2%）；
//! 轴线/标注/筛选外细线在块内线宽提到 1.01 避开 tiny-skia hairline
//! 裁剪相位错位（见 render_missing_rect），比直绘略实；
//! 半透明图元先在透明块上混合再合成，与直接在底色上混合有 ±1 级
//! 量化差；高亮为叠加近似（见下）。ratio=1 且块偏移为整数像素时
//! 与直绘仅差上述量化级（单元测试断言）。

use crate::{CadDocument, CadPrimitive, CadRenderOptions, ComponentCategory, aci_to_rgba};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;

/// 块边长（像素，档位缩放下）。960×600 画布可见块约 2×2~3×3。
pub(crate) const TILE_PX: u32 = 512;
/// 块边距（像素）：合成重采样取邻块像素、防接缝；须 ≥ 最大描边半宽+AA 余量。
const TILE_PAD: u32 = 4;
/// LRU 上限（块）：单块 (512+8)²×4B ≈ 1.08MB，上限约 43MB。
const MAX_CACHED_TILES: usize = 40;
/// 缺块包围矩形离屏像素上限（约 16MB）；超过按行分片渲染。
const MAX_UNION_PIXELS: u64 = 4_194_304;
/// 图元数低于此值直绘：小图全量描边比哈希+整画布合成便宜。
pub(crate) const MIN_PRIMITIVES_FOR_CACHE: usize = 2000;
/// 每倍频程档位数：档距 2^(1/16)≈1.044，合成重采样比 ∈ [0.979, 1.022]，
/// 线宽误差 ≤2.2%；档更细则跨档重绘更频繁、更粗则档内缩放更糊。
const TIER_STEPS_PER_OCTAVE: f64 = 16.0;
/// 画布底色（与 lib.rs 填充一致），高亮压暗叠加用。
const BG_RGB: (u8, u8, u8) = (22, 26, 34);
/// 高亮压暗叠加的不透明度：不透明图元压到等效 alpha≈110（与旧版
/// 高亮时非高亮图元 alpha=110 对齐），半透明图元（轴线/标注/筛选外）
/// 会比旧版更淡一些，属叠加近似。
const HIGHLIGHT_DIM_ALPHA: u8 = 145;

type BBox = (f64, f64, f64, f64);
/// 块键：(样式哈希, 缩放档位指数, 块列, 块行)
type TileKey = (u64, i32, i64, i64);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TileCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub cached_tiles: usize,
}

#[derive(Default)]
struct TileCacheState {
    /// 代际键：图元内容哈希；变化时清空全部块与包围盒。
    content_hash: Option<u64>,
    /// 与 content_hash 对应的图元包围盒（离屏渲染预裁剪/高亮重描裁剪用）。
    bboxes: Vec<Option<BBox>>,
    /// 块内容；None = 空块（无图元落入），同样缓存避免每帧重扫。
    tiles: HashMap<TileKey, Option<Rc<tiny_skia::Pixmap>>>,
    /// LRU 顺序（队尾最近使用）。
    lru: VecDeque<TileKey>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

thread_local! {
    static TILE_CACHE: RefCell<TileCacheState> = RefCell::new(TileCacheState::default());
}

pub(crate) fn tile_cache_stats() -> TileCacheStats {
    TILE_CACHE.with(|c| {
        let c = c.borrow();
        TileCacheStats {
            hits: c.hits,
            misses: c.misses,
            evictions: c.evictions,
            cached_tiles: c.tiles.len(),
        }
    })
}

#[cfg(test)]
pub(crate) fn clear_tile_cache() {
    TILE_CACHE.with(|c| *c.borrow_mut() = TileCacheState::default());
}

/// FxHash 式快速混合（rotate+乘奇数），内容/样式哈希共用。
/// 非密码学哈希：64 位碰撞概率可忽略，本地图纸无对抗输入。
struct FastHash(u64);

impl FastHash {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn mix(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.mix(b.len() as u64);
        let mut chunks = b.chunks_exact(8);
        for c in &mut chunks {
            self.mix(u64::from_le_bytes(c.try_into().unwrap()));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut buf = [0u8; 8];
            buf[..rem.len()].copy_from_slice(rem);
            self.mix(u64::from_le_bytes(buf));
        }
    }
    fn f64(&mut self, v: f64) {
        self.mix(v.to_bits());
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// 图元内容哈希：任一图元的类别/图层/坐标/颜色变化都改变哈希。
fn content_hash(doc: &CadDocument) -> u64 {
    let mut h = FastHash::new(0x9e37_79b9_7f4a_7c15);
    h.mix(doc.primitives.len() as u64);
    for prim in &doc.primitives {
        match prim {
            CadPrimitive::Line {
                layer,
                x1,
                y1,
                x2,
                y2,
                color_idx,
                block_instance,
            } => {
                h.mix(1);
                h.bytes(layer.as_bytes());
                for v in [x1, y1, x2, y2] {
                    h.f64(*v);
                }
                h.mix(*color_idx as i64 as u64);
                h.mix(block_instance.map(|i| i as u64 + 1).unwrap_or(0));
            }
            CadPrimitive::Polyline {
                layer,
                pts,
                closed,
                color_idx,
                block_instance,
            } => {
                h.mix(2);
                h.bytes(layer.as_bytes());
                h.mix(pts.len() as u64);
                h.mix(*closed as u64);
                for &(x, y) in pts {
                    h.f64(x);
                    h.f64(y);
                }
                h.mix(*color_idx as i64 as u64);
                h.mix(block_instance.map(|i| i as u64 + 1).unwrap_or(0));
            }
            CadPrimitive::Circle {
                layer,
                cx,
                cy,
                r,
                color_idx,
                block_instance,
            } => {
                h.mix(3);
                h.bytes(layer.as_bytes());
                for v in [cx, cy, r] {
                    h.f64(*v);
                }
                h.mix(*color_idx as i64 as u64);
                h.mix(block_instance.map(|i| i as u64 + 1).unwrap_or(0));
            }
            CadPrimitive::Arc {
                layer,
                cx,
                cy,
                r,
                start_deg,
                end_deg,
                color_idx,
                block_instance,
            } => {
                h.mix(4);
                h.bytes(layer.as_bytes());
                for v in [cx, cy, r, start_deg, end_deg] {
                    h.f64(*v);
                }
                h.mix(*color_idx as i64 as u64);
                h.mix(block_instance.map(|i| i as u64 + 1).unwrap_or(0));
            }
        }
    }
    h.finish()
}

/// 样式哈希：图层名+可见性（类别由图层名派生）、类别筛选、快速预览。
/// 高亮/选中/徽章等动态层不入哈希。
fn style_hash(doc: &CadDocument, opts: &CadRenderOptions) -> u64 {
    let mut h = FastHash::new(0xc2b2_ae3d_27d4_eb4f);
    h.mix(doc.layers.len() as u64);
    for (name, stat) in &doc.layers {
        h.bytes(name.as_bytes());
        h.mix(stat.visible as u64);
    }
    h.mix(match opts.category_filter {
        None => 0,
        Some(cat) => 1 + cat as u64,
    });
    h.mix(opts.fast_preview as u64);
    h.mix(opts.review_coloring as u64);
    // 未认领标红集合入哈希：集合变化必须失效块缓存
    let mut un: Vec<usize> = opts.unclaimed_prims.iter().copied().collect();
    un.sort_unstable();
    h.mix(un.len() as u64);
    for i in un {
        h.mix(i as u64 + 1);
    }
    h.finish()
}

/// 图元包围盒（世界坐标）；坐标非有限或空多段线返回 None（分块路径跳过，
/// 与直绘时路径构建失败/被裁剪的可见结果一致）。
fn primitive_bbox(prim: &CadPrimitive) -> Option<BBox> {
    let bb = match prim {
        CadPrimitive::Line { x1, y1, x2, y2, .. } => {
            (x1.min(*x2), y1.min(*y2), x1.max(*x2), y1.max(*y2))
        }
        CadPrimitive::Polyline { pts, .. } => {
            let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
            let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
            for &(x, y) in pts {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
            (min_x, min_y, max_x, max_y)
        }
        CadPrimitive::Circle { cx, cy, r, .. } | CadPrimitive::Arc { cx, cy, r, .. } => {
            let r = r.abs();
            (cx - r, cy - r, cx + r, cy + r)
        }
    };
    if [bb.0, bb.1, bb.2, bb.3].iter().all(|v| v.is_finite()) {
        Some(bb)
    } else {
        None
    }
}

fn prim_layer_color(prim: &CadPrimitive) -> (&str, i16) {
    match prim {
        CadPrimitive::Line {
            layer, color_idx, ..
        }
        | CadPrimitive::Polyline {
            layer, color_idx, ..
        }
        | CadPrimitive::Circle {
            layer, color_idx, ..
        }
        | CadPrimitive::Arc {
            layer, color_idx, ..
        } => (layer.as_str(), *color_idx),
    }
}

/// 单图元绘制样式。着色优先级与旧版一致：追溯高亮 > 类别筛选压暗 >
/// 高亮时其余图元压暗 > 类别色（墙/柱加粗）。
struct PrimStyle {
    r: u8,
    g: u8,
    b: u8,
    alpha: u8,
    width: f32,
    /// 闭合墙/柱轮廓填充 alpha（非闭合图元在绘制时忽略）。
    fill_alpha: Option<u8>,
}

fn prim_style(
    cat: ComponentCategory,
    color_idx: i16,
    is_hl: bool,
    filtered_out: bool,
    category_focused: bool,
    highlight_active: bool,
    review_coloring: bool,
    unclaimed: bool,
) -> PrimStyle {
    let (r, g, b, alpha, width) = if is_hl {
        (251, 191, 36, 255, 3.6) // 琥珀金高亮所追溯图层（筛选时保留全亮便于追溯）
    } else if filtered_out {
        // beta.30 B3：筛选外类别降到约35%亮度（alpha 89）而非近乎隐藏，
        // 线宽按类别原宽0.7倍保底1.1，未认领标红也一并压暗
        let (r0, g0, b0) = if unclaimed && review_coloring {
            (248, 48, 48)
        } else {
            cat.color_rgb()
        };
        let base_w: f32 = match cat {
            ComponentCategory::Wall | ComponentCategory::ConcreteWall => 2.6,
            ComponentCategory::Column => 2.8,
            ComponentCategory::Beam => 1.9,
            ComponentCategory::DoorWindow => 1.6,
            _ => 1.2,
        };
        (r0, g0, b0, 89, (base_w * 0.7).max(1.1))
    } else if category_focused && cat == ComponentCategory::Column {
        let (r0, g0, b0) = cat.color_rgb();
        (r0, g0, b0, 255, 4.0) // B3 只看柱：加粗描边（填充见下近实心）
    } else if category_focused && cat == ComponentCategory::Beam {
        let (r0, g0, b0) = cat.color_rgb();
        (r0, g0, b0, 255, 2.8) // B3 只看梁：加粗
    } else if unclaimed && review_coloring {
        (248, 48, 48, 255, 3.2) // 复核标红：未被任何构件认领的墙层线条
    } else if highlight_active {
        let (r0, g0, b0) = cat.color_rgb();
        (r0, g0, b0, 110, 1.0)
    } else if !review_coloring {
        // 复核着色关：按图元原始 ACI 颜色绘制
        let (a, bb, c) = aci_to_rgba(color_idx);
        (a, bb, c, 220, 1.4)
    } else {
        let (r0, g0, b0) = cat.color_rgb();
        match cat {
            ComponentCategory::Wall | ComponentCategory::ConcreteWall => (r0, g0, b0, 255, 2.6),
            ComponentCategory::Column => (r0, g0, b0, 255, 2.8),
            ComponentCategory::Beam => (r0, g0, b0, 240, 1.9),
            ComponentCategory::DoorWindow => (r0, g0, b0, 235, 1.6),
            ComponentCategory::Axis | ComponentCategory::Annotation => (r0, g0, b0, 130, 0.9),
            ComponentCategory::Other => {
                let (a, bb, c) = aci_to_rgba(color_idx);
                (a, bb, c, 200, 1.2)
            }
        }
    };
    let fill_alpha = if matches!(
        cat,
        ComponentCategory::Wall | ComponentCategory::ConcreteWall | ComponentCategory::Column
    ) {
        if filtered_out && !is_hl {
            Some(16) // 46×35%：筛选外墙/柱保留实体感
        } else if category_focused && cat == ComponentCategory::Column && !is_hl {
            Some(205) // B3 只看柱近实心填充
        } else {
            Some(if is_hl { 70 } else { 46 })
        }
    } else {
        None
    };
    PrimStyle {
        r,
        g,
        b,
        alpha,
        width,
        fill_alpha,
    }
}

/// 绘制单个图元到目标 pixmap（画布或离屏矩形共用）。
/// `to_s` 为世界->目标像素坐标变换；视口裁剪按目标尺寸+40px 余量，
/// 与旧版直绘一致。
fn draw_primitive(
    pixmap: &mut tiny_skia::Pixmap,
    prim: &CadPrimitive,
    style: &PrimStyle,
    fast_preview: bool,
    to_s: &dyn Fn(f64, f64) -> (f32, f32),
) {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(
        style.r,
        style.g,
        style.b,
        style.alpha,
    ));
    paint.anti_alias = !fast_preview;
    let stroke = tiny_skia::Stroke {
        width: style.width,
        ..Default::default()
    };

    let mut pb = tiny_skia::PathBuilder::new();
    match prim {
        CadPrimitive::Line { x1, y1, x2, y2, .. } => {
            let p1 = to_s(*x1, *y1);
            let p2 = to_s(*x2, *y2);
            pb.move_to(p1.0, p1.1);
            pb.line_to(p2.0, p2.1);
        }
        CadPrimitive::Polyline { pts, closed, .. } => {
            if let Some((x0, y0)) = pts.first() {
                let p0 = to_s(*x0, *y0);
                pb.move_to(p0.0, p0.1);
                for &(x, y) in pts.iter().skip(1) {
                    let p = to_s(x, y);
                    pb.line_to(p.0, p.1);
                }
                if *closed {
                    pb.close();
                }
            }
        }
        CadPrimitive::Circle { cx, cy, r, .. } => {
            let seg = if fast_preview { 14 } else { 36 };
            for i in 0..=seg {
                let ang = (i as f64) * 2.0 * std::f64::consts::PI / seg as f64;
                let p = to_s(cx + r * ang.cos(), cy + r * ang.sin());
                if i == 0 {
                    pb.move_to(p.0, p.1);
                } else {
                    pb.line_to(p.0, p.1);
                }
            }
            pb.close();
        }
        CadPrimitive::Arc {
            cx,
            cy,
            r,
            start_deg,
            end_deg,
            ..
        } => {
            let mut sweep = (end_deg - start_deg).rem_euclid(360.0);
            if sweep <= 0.0 {
                sweep = 360.0;
            }
            let seg = if fast_preview { 10 } else { 24 };
            for i in 0..=seg {
                let ang = (start_deg + sweep * (i as f64) / seg as f64).to_radians();
                let p = to_s(cx + r * ang.cos(), cy + r * ang.sin());
                if i == 0 {
                    pb.move_to(p.0, p.1);
                } else {
                    pb.line_to(p.0, p.1);
                }
            }
        }
    }
    if let Some(path) = pb.finish() {
        // 视口裁剪：完全在目标外的图元跳过绘制（大图拖拽/放大时省大量绘制）
        let (vw, vh) = (pixmap.width() as f32, pixmap.height() as f32);
        let bb = path.bounds();
        if bb.right() < -40.0
            || bb.bottom() < -40.0
            || bb.left() > vw + 40.0
            || bb.top() > vh + 40.0
        {
            return;
        }
        // 墙/柱闭合轮廓半透明填充，一眼认出构件实体
        let is_closed_poly = matches!(prim, CadPrimitive::Polyline { closed: true, .. })
            || matches!(prim, CadPrimitive::Circle { .. });
        if is_closed_poly {
            if let Some(fill_alpha) = style.fill_alpha {
                let mut fill = tiny_skia::Paint::default();
                fill.set_color(tiny_skia::Color::from_rgba8(
                    style.r, style.g, style.b, fill_alpha,
                ));
                fill.anti_alias = !fast_preview;
                pixmap.fill_path(
                    &path,
                    &fill,
                    tiny_skia::FillRule::Winding,
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
        }
        pixmap.stroke_path(
            &path,
            &paint,
            &stroke,
            tiny_skia::Transform::identity(),
            None,
        );
    }
}

/// 静态图元层入口：`use_cache` 时走分块缓存+动态高亮叠加，
/// 否则原全量直绘（高亮烘焙进图元着色，与旧版像素一致）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_static_primitives(
    pixmap: &mut tiny_skia::Pixmap,
    doc: &CadDocument,
    opts: &CadRenderOptions,
    visible_layers: &HashSet<&str>,
    layer_cat: &HashMap<&str, ComponentCategory>,
    scale: f64,
    center: (f64, f64),
    canvas_center: (f64, f64),
    use_cache: bool,
) {
    if use_cache && scale.is_finite() && scale > 0.0 {
        if draw_static_tiled(
            pixmap,
            doc,
            opts,
            visible_layers,
            layer_cat,
            scale,
            center,
            canvas_center,
        ) {
            return;
        }
        // 分块路径不可用（坐标溢出等）：回退直绘
    }
    draw_static_direct(
        pixmap,
        doc,
        opts,
        visible_layers,
        layer_cat,
        scale,
        center,
        canvas_center,
    );
}

/// 原全量直绘：逐图元描边，高亮/筛选着色全部烘焙。
#[allow(clippy::too_many_arguments)]
fn draw_static_direct(
    pixmap: &mut tiny_skia::Pixmap,
    doc: &CadDocument,
    opts: &CadRenderOptions,
    visible_layers: &HashSet<&str>,
    layer_cat: &HashMap<&str, ComponentCategory>,
    scale: f64,
    center: (f64, f64),
    canvas_center: (f64, f64),
) {
    let highlight_layer = opts.highlight_layer.as_deref();
    let to_s = |wx: f64, wy: f64| -> (f32, f32) {
        (
            (canvas_center.0 + (wx - center.0) * scale) as f32,
            (canvas_center.1 - (wy - center.1) * scale) as f32,
        )
    };
    for (prim_idx, prim) in doc.primitives.iter().enumerate() {
        let (layer, color_idx) = prim_layer_color(prim);
        if !visible_layers.contains(layer) {
            continue;
        }
        let cat = layer_cat
            .get(layer)
            .copied()
            .unwrap_or(ComponentCategory::Other);
        let is_hl = highlight_layer == Some(layer);
        let filtered_out = opts.category_filter.map(|f| f != cat).unwrap_or(false);
        let style = prim_style(
            cat,
            color_idx,
            is_hl,
            filtered_out,
            opts.category_filter == Some(cat),
            highlight_layer.is_some(),
            opts.review_coloring,
            opts.unclaimed_prims.contains(&prim_idx),
        );
        draw_primitive(pixmap, prim, &style, opts.fast_preview, &to_s);
    }
}

/// 分块缓存路径。返回 false 表示不可用、调用方回退直绘
/// （此时保证尚未向 pixmap 写入任何像素）。
#[allow(clippy::too_many_arguments)]
fn draw_static_tiled(
    pixmap: &mut tiny_skia::Pixmap,
    doc: &CadDocument,
    opts: &CadRenderOptions,
    visible_layers: &HashSet<&str>,
    layer_cat: &HashMap<&str, ComponentCategory>,
    scale: f64,
    center: (f64, f64),
    canvas_center: (f64, f64),
) -> bool {
    // 缩放档位：scale 量化到 2^(k/8)，块在档位缩放下渲染
    let tier_exp = (scale.log2() * TIER_STEPS_PER_OCTAVE).round();
    if !tier_exp.is_finite() || tier_exp.abs() > 4096.0 {
        return false;
    }
    let tier_exp = tier_exp as i32;
    let tier_scale = (tier_exp as f64 / TIER_STEPS_PER_OCTAVE).exp2();
    let cell = TILE_PX as f64 / tier_scale;
    if !cell.is_finite() || cell <= 0.0 {
        return false;
    }
    let (width, height) = (pixmap.width() as f64, pixmap.height() as f64);
    // 视口世界范围 -> 可见块范围（块数由画布尺寸/TILE_PX 界定，与缩放无关）
    let wx_min = center.0 - canvas_center.0 / scale;
    let wx_max = center.0 + (width - canvas_center.0) / scale;
    let wy_min = center.1 - (height - canvas_center.1) / scale;
    let wy_max = center.1 + canvas_center.1 / scale;
    let tx_range = (wx_min / cell).floor()..=(wx_max / cell).floor();
    let ty_range = (wy_min / cell).floor()..=(wy_max / cell).floor();
    let (tx0, tx1) = (*tx_range.start(), *tx_range.end());
    let (ty0, ty1) = (*ty_range.start(), *ty_range.end());
    // 块坐标须能安全转 i64 且块数有界（异常画布/坐标回退直绘）
    if ![tx0, tx1, ty0, ty1]
        .iter()
        .all(|v| v.is_finite() && v.abs() < 4.0e15)
        || tx1 - tx0 > 64.0
        || ty1 - ty0 > 64.0
    {
        return false;
    }
    let (tx0, tx1, ty0, ty1) = (tx0 as i64, tx1 as i64, ty0 as i64, ty1 as i64);

    let content = content_hash(doc);
    let style = style_hash(doc, opts);

    TILE_CACHE.with(|cache| {
        let mut state = cache.borrow_mut();
        // 代际失效：图元内容变化 -> 清空全部块、重算包围盒
        if state.content_hash != Some(content) {
            state.content_hash = Some(content);
            state.bboxes = doc.primitives.iter().map(primitive_bbox).collect();
            state.tiles.clear();
            state.lru.clear();
        }

        // 可见块命中/缺失统计与 LRU 触摸
        let mut visible_keys: Vec<TileKey> = Vec::new();
        let mut missing: Vec<(i64, i64)> = Vec::new();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let key = (style, tier_exp, tx, ty);
                visible_keys.push(key);
                if state.tiles.contains_key(&key) {
                    state.hits += 1;
                    touch_lru(&mut state.lru, key);
                } else {
                    state.misses += 1;
                    missing.push((tx, ty));
                }
            }
        }

        // 缺块取包围矩形一次离屏渲染后切片入缓存（而非逐块/逐行扫描图元，
        // 且同一批缺块内部无接缝）；包围矩形过大（异常大画布）时按行分片，
        // 控制离屏 pixmap 内存。
        if !missing.is_empty() {
            let (mx0, mx1) = (
                missing.iter().map(|m| m.0).min().unwrap(),
                missing.iter().map(|m| m.0).max().unwrap(),
            );
            let (my0, my1) = (
                missing.iter().map(|m| m.1).min().unwrap(),
                missing.iter().map(|m| m.1).max().unwrap(),
            );
            let union_px = ((mx1 - mx0 + 1) as u64 * TILE_PX as u64 + 2 * TILE_PAD as u64)
                * ((my1 - my0 + 1) as u64 * TILE_PX as u64 + 2 * TILE_PAD as u64);
            if union_px <= MAX_UNION_PIXELS {
                render_missing_rect(
                    &mut state,
                    doc,
                    opts,
                    visible_layers,
                    layer_cat,
                    style,
                    tier_exp,
                    tier_scale,
                    cell,
                    mx0,
                    mx1,
                    my0,
                    my1,
                    &missing,
                );
            } else {
                let mut by_row: BTreeMap<i64, Vec<(i64, i64)>> = BTreeMap::new();
                for m in &missing {
                    by_row.entry(m.1).or_default().push(*m);
                }
                for (ty, row_missing) in &by_row {
                    let (rx0, rx1) = (
                        row_missing.iter().map(|m| m.0).min().unwrap(),
                        row_missing.iter().map(|m| m.0).max().unwrap(),
                    );
                    render_missing_rect(
                        &mut state,
                        doc,
                        opts,
                        visible_layers,
                        layer_cat,
                        style,
                        tier_exp,
                        tier_scale,
                        cell,
                        rx0,
                        rx1,
                        *ty,
                        *ty,
                        row_missing,
                    );
                }
            }
        }
        evict_lru(&mut state, &visible_keys);

        // 合成可见块：mask 把每块裁到其屏幕分区（分区边界取整后相邻块
        // 共用同一边界值，保证无重叠/无缝隙），边距像素供重采样取邻块内容。
        let ratio = (scale / tier_scale) as f32;
        let screen_x = |tx: i64| canvas_center.0 + (tx as f64 * cell - center.0) * scale;
        let screen_y_top = |ty: i64| canvas_center.1 - ((ty + 1) as f64 * cell - center.1) * scale;
        let mut mask = tiny_skia::Mask::new(pixmap.width(), pixmap.height());
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let key = (style, tier_exp, tx, ty);
                let Some(Some(tile)) = state.tiles.get(&key) else {
                    continue; // 空块不合成
                };
                let tile = Rc::clone(tile);
                let (sx, sy) = (screen_x(tx), screen_y_top(ty));
                let paint = tiny_skia::PixmapPaint {
                    opacity: 1.0,
                    quality: if opts.fast_preview {
                        tiny_skia::FilterQuality::Nearest
                    } else {
                        tiny_skia::FilterQuality::Bilinear
                    },
                    ..Default::default()
                };
                let transform = tiny_skia::Transform {
                    sx: ratio,
                    kx: 0.0,
                    ky: 0.0,
                    sy: ratio,
                    tx: (sx - TILE_PAD as f64 * ratio as f64) as f32,
                    ty: (sy - TILE_PAD as f64 * ratio as f64) as f32,
                };
                match mask.as_mut() {
                    Some(mask) => {
                        let rect = tile_screen_rect(
                            sx,
                            screen_x(tx + 1),
                            sy,
                            screen_y_top(ty - 1),
                            pixmap.width(),
                            pixmap.height(),
                        );
                        if let Some((x0, y0, x1, y1)) = rect {
                            set_mask_rect(mask, pixmap.width(), x0, y0, x1, y1, 255);
                            pixmap.draw_pixmap(
                                0,
                                0,
                                (&*tile).as_ref(),
                                &paint,
                                transform,
                                Some(mask),
                            );
                            set_mask_rect(mask, pixmap.width(), x0, y0, x1, y1, 0);
                        }
                    }
                    None => {
                        // mask 分配失败（画布尺寸异常）：无裁剪合成，边距区
                        // 可能重复混合，属兜底路径
                        pixmap.draw_pixmap(0, 0, (&*tile).as_ref(), &paint, transform, None);
                    }
                }
            }
        }

        // 高亮为动态层：压暗叠加 + 高亮图层图元重描（不入缓存键，
        // 切换高亮图层不失效块缓存）
        if let Some(hl) = opts.highlight_layer.as_deref() {
            draw_highlight_overlay(
                pixmap,
                doc,
                opts,
                visible_layers,
                layer_cat,
                &state.bboxes,
                hl,
                scale,
                center,
                canvas_center,
            );
        }
    });
    true
}

fn touch_lru(lru: &mut VecDeque<TileKey>, key: TileKey) {
    if let Some(pos) = lru.iter().position(|k| *k == key) {
        lru.remove(pos);
    }
    lru.push_back(key);
}

/// LRU 淘汰到上限；当前可见块不淘汰（画布异常大时允许暂时超限，
/// 保证本帧合成完整）。
fn evict_lru(state: &mut TileCacheState, visible: &[TileKey]) {
    let visible: HashSet<TileKey> = visible.iter().copied().collect();
    while state.tiles.len() > MAX_CACHED_TILES {
        let Some(pos) = state.lru.iter().position(|k| !visible.contains(k)) else {
            break;
        };
        let key = state.lru.remove(pos).unwrap();
        state.tiles.remove(&key);
        state.evictions += 1;
    }
}

/// 渲染缺块包围矩形：离屏（透明底、基础着色含类别筛选、不含高亮），
/// 图元先按包围盒与矩形世界范围（含边距）裁剪，再逐块切片入缓存。
#[allow(clippy::too_many_arguments)]
fn render_missing_rect(
    state: &mut TileCacheState,
    doc: &CadDocument,
    opts: &CadRenderOptions,
    visible_layers: &HashSet<&str>,
    layer_cat: &HashMap<&str, ComponentCategory>,
    style: u64,
    tier_exp: i32,
    tier_scale: f64,
    cell: f64,
    tx_min: i64,
    tx_max: i64,
    ty_min: i64,
    ty_max: i64,
    missing: &[(i64, i64)],
) {
    let strip_w = ((tx_max - tx_min + 1) as u32) * TILE_PX + 2 * TILE_PAD;
    let strip_h = ((ty_max - ty_min + 1) as u32) * TILE_PX + 2 * TILE_PAD;
    let Some(mut strip) = tiny_skia::Pixmap::new(strip_w, strip_h) else {
        return; // 分配失败：本帧缺块留空，下帧重试（不写入空块标记）
    };
    // 矩形世界范围：左 = tx_min*cell，上 = (ty_max+1)*cell；像素含四周边距
    let left = tx_min as f64 * cell;
    let top = (ty_max + 1) as f64 * cell;
    let pad_world = TILE_PAD as f64 / tier_scale;
    let union = (
        left - pad_world,
        ty_min as f64 * cell - pad_world,
        (tx_max + 1) as f64 * cell + pad_world,
        top + pad_world,
    );
    let to_s = |wx: f64, wy: f64| -> (f32, f32) {
        (
            (TILE_PAD as f64 + (wx - left) * tier_scale) as f32,
            (TILE_PAD as f64 + (top - wy) * tier_scale) as f32,
        )
    };
    for (prim_idx, (prim, bbox)) in doc.primitives.iter().zip(state.bboxes.iter()).enumerate() {
        let Some(bb) = bbox else { continue };
        // 包围盒预裁剪：与矩形范围（含描边余量）不交的图元不建路径。
        // 描边半宽最大 1.4px（基础着色），边距 4px 已覆盖。
        if bb.2 < union.0 || bb.0 > union.2 || bb.3 < union.1 || bb.1 > union.3 {
            continue;
        }
        let (layer, color_idx) = prim_layer_color(prim);
        if !visible_layers.contains(layer) {
            continue;
        }
        let cat = layer_cat
            .get(layer)
            .copied()
            .unwrap_or(ComponentCategory::Other);
        let filtered_out = opts.category_filter.map(|f| f != cat).unwrap_or(false);
        // 基础着色：无高亮（高亮走动态叠加层）
        let mut style = prim_style(
            cat,
            color_idx,
            false,
            filtered_out,
            opts.category_filter == Some(cat),
            false,
            opts.review_coloring,
            opts.unclaimed_prims.contains(&prim_idx),
        );
        // tiny-skia 把线宽 <=1.0 的抗锯齿描边当 hairline 走增量步进光栅化，
        // 其相位取决于线段被离屏边界裁剪的起点：同一条浅斜轴线在相邻块里
        // 会错位约 0.5px、在块边界形成折角（实测）。块内把 hairline 线宽
        // 提到 1.01 走几何轮廓描边，位置与裁剪无关；代价是轴线/标注/
        // 筛选外细线比直绘略实（alpha 不再被线宽调制）。快速预览无抗锯齿、
        // 本就不走 hairline，保持原线宽与直绘一致。
        if !opts.fast_preview && style.width <= 1.0 {
            style.width = 1.01;
        }
        draw_primitive(&mut strip, prim, &style, opts.fast_preview, &to_s);
    }
    // 切片入缓存：全透明块记为空块
    let tile_size = (TILE_PX + 2 * TILE_PAD) as usize;
    for &(tx, ty) in missing {
        let src_x = ((tx - tx_min) as u32 * TILE_PX) as usize;
        let src_y = ((ty_max - ty) as u32 * TILE_PX) as usize;
        let mut tile = tiny_skia::Pixmap::new(tile_size as u32, tile_size as u32);
        let mut empty = true;
        if let Some(tile) = tile.as_mut() {
            let src = strip.data();
            let dst = tile.data_mut();
            for row in 0..tile_size {
                let s = ((src_y + row) * strip_w as usize + src_x) * 4;
                let d = row * tile_size * 4;
                let slice = &src[s..s + tile_size * 4];
                if empty && slice.iter().any(|&b| b != 0) {
                    empty = false;
                }
                dst[d..d + tile_size * 4].copy_from_slice(slice);
            }
        }
        let key = (style, tier_exp, tx, ty);
        state
            .tiles
            .insert(key, if empty { None } else { tile.map(Rc::new) });
        touch_lru(&mut state.lru, key);
    }
}

/// 块屏幕分区矩形（取整、裁到画布）；空矩形返回 None。
fn tile_screen_rect(
    x_left: f64,
    x_right: f64,
    y_top: f64,
    y_bottom: f64,
    width: u32,
    height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let clamp = |v: f64, max: u32| (v.round() as i64).clamp(0, max as i64) as u32;
    let (x0, x1) = (clamp(x_left, width), clamp(x_right, width));
    let (y0, y1) = (clamp(y_top, height), clamp(y_bottom, height));
    if x1 > x0 && y1 > y0 {
        Some((x0, y0, x1, y1))
    } else {
        None
    }
}

fn set_mask_rect(
    mask: &mut tiny_skia::Mask,
    width: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    v: u8,
) {
    let data = mask.data_mut();
    for y in y0..y1 {
        let start = (y * width + x0) as usize;
        data[start..start + (x1 - x0) as usize].fill(v);
    }
}

/// 高亮动态叠加：整画布压暗（底色 alpha=145）后重描高亮图层图元
/// （琥珀金加粗+闭合填充，与旧版高亮着色一致）。
/// 与旧版烘焙高亮的差异：底图一并被压暗；非高亮半透明图元
/// （轴线/标注/筛选外）比旧版更淡；高亮图元画在所有图元之上
/// （旧版按图元顺序交错）。换取切换高亮不失效块缓存。
#[allow(clippy::too_many_arguments)]
fn draw_highlight_overlay(
    pixmap: &mut tiny_skia::Pixmap,
    doc: &CadDocument,
    opts: &CadRenderOptions,
    visible_layers: &HashSet<&str>,
    layer_cat: &HashMap<&str, ComponentCategory>,
    bboxes: &[Option<BBox>],
    highlight_layer: &str,
    scale: f64,
    center: (f64, f64),
    canvas_center: (f64, f64),
) {
    if let Some(rect) =
        tiny_skia::Rect::from_xywh(0.0, 0.0, pixmap.width() as f32, pixmap.height() as f32)
    {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(tiny_skia::Color::from_rgba8(
            BG_RGB.0,
            BG_RGB.1,
            BG_RGB.2,
            HIGHLIGHT_DIM_ALPHA,
        ));
        pixmap.fill_rect(rect, &paint, tiny_skia::Transform::identity(), None);
    }
    if !visible_layers.contains(highlight_layer) {
        return;
    }
    let cat = layer_cat
        .get(highlight_layer)
        .copied()
        .unwrap_or(ComponentCategory::Other);
    let style = prim_style(cat, 7, true, false, false, true, true, false);
    // 视口世界范围（外扩描边余量）做包围盒裁剪
    let margin = 48.0 / scale;
    let view = (
        center.0 - canvas_center.0 / scale - margin,
        center.1 - (pixmap.height() as f64 - canvas_center.1) / scale - margin,
        center.0 + (pixmap.width() as f64 - canvas_center.0) / scale + margin,
        center.1 + canvas_center.1 / scale + margin,
    );
    let to_s = |wx: f64, wy: f64| -> (f32, f32) {
        (
            (canvas_center.0 + (wx - center.0) * scale) as f32,
            (canvas_center.1 - (wy - center.1) * scale) as f32,
        )
    };
    for (prim, bbox) in doc.primitives.iter().zip(bboxes.iter()) {
        let (layer, _) = prim_layer_color(prim);
        if layer != highlight_layer {
            continue;
        }
        if let Some(bb) = bbox {
            if bb.2 < view.0 || bb.0 > view.2 || bb.3 < view.1 || bb.1 > view.3 {
                continue;
            }
        }
        draw_primitive(pixmap, prim, &style, opts.fast_preview, &to_s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CadDocument, ImportDiagnostics, LayerSemantic, LayerStat, render_cad_pixmap_for_test,
    };
    use std::collections::BTreeMap;

    /// 合成大图：8192×6144 世界范围，墙/柱/轴线/其他图层混合图元
    /// （线/闭合多段线/圆/弧），图元数可调。
    fn synthetic_doc(n: usize) -> CadDocument {
        let mut primitives = Vec::new();
        // 确定性伪随机（LCG），避免测试依赖随机源
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut rnd = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        for i in 0..n {
            let x = rnd() * 7800.0;
            let y = rnd() * 5800.0;
            let layer = match i % 4 {
                0 => "WALL",
                1 => "COLUMN",
                2 => "AXIS",
                _ => "ROOM",
            };
            primitives.push(match i % 5 {
                0 => CadPrimitive::Line {
                    layer: layer.into(),
                    x1: x,
                    y1: y,
                    x2: x + 300.0 + rnd() * 600.0,
                    y2: y + (rnd() - 0.5) * 400.0,
                    color_idx: 7,
                    block_instance: None,
                },
                1 => CadPrimitive::Polyline {
                    layer: layer.into(),
                    pts: vec![
                        (x, y),
                        (x + 240.0, y),
                        (x + 240.0, y + 180.0),
                        (x, y + 180.0),
                    ],
                    closed: true,
                    color_idx: 3,
                    block_instance: None,
                },
                2 => CadPrimitive::Circle {
                    layer: layer.into(),
                    cx: x,
                    cy: y,
                    r: 60.0 + rnd() * 120.0,
                    color_idx: 1,
                    block_instance: None,
                },
                3 => CadPrimitive::Arc {
                    layer: layer.into(),
                    cx: x,
                    cy: y,
                    r: 100.0 + rnd() * 200.0,
                    start_deg: rnd() * 180.0,
                    end_deg: 180.0 + rnd() * 180.0,
                    color_idx: 5,
                    block_instance: None,
                },
                _ => CadPrimitive::Polyline {
                    layer: layer.into(),
                    pts: vec![(x, y), (x + 150.0, y + 90.0), (x + 320.0, y - 40.0)],
                    closed: false,
                    color_idx: 2,
                    block_instance: None,
                },
            });
        }
        let mut layers = BTreeMap::new();
        for name in ["WALL", "COLUMN", "AXIS", "ROOM"] {
            layers.insert(
                name.to_string(),
                LayerStat {
                    layer_name: name.to_string(),
                    entity_count: n / 4,
                    text_count: 0,
                    total_length_raw: 0.0,
                    closed_regions: Vec::new(),
                    block_counts: BTreeMap::new(),
                    visible: true,
                    semantic: LayerSemantic::Quantifiable,
                },
            );
        }
        CadDocument {
            display_name: "tile-cache-test".into(),
            source_sha256: "test".into(),
            primitives,
            layers,
            bounds: (0.0, 0.0, 8192.0, 6144.0),
            view_bounds: Some((0.0, 0.0, 8192.0, 6144.0)),
            raw_entity_count: n,
            diagnostics: ImportDiagnostics::default(),
            note: String::new(),
            scale: 0.001,
            unit_source: Default::default(),
            unit_label: "mm".into(),
            insunits_code: None,
            block_instances: Vec::new(),
            text_items: Vec::new(),
            underlay: None,
        }
    }

    /// focus 8192×6144 + 画布 1088×832 => scale 恰为 0.125 = 2^-3，
    /// 落在档位中心（ratio=1），块偏移为整数像素。
    fn base_opts() -> CadRenderOptions {
        CadRenderOptions {
            zoom: 1.0,
            focus_bounds: Some((0.0, 0.0, 8192.0, 6144.0)),
            show_region_badges: false,
            ..Default::default()
        }
    }

    const W: u32 = 1088;
    const H: u32 = 832;

    fn render(doc: &CadDocument, opts: &CadRenderOptions, use_cache: bool) -> tiny_skia::Pixmap {
        render_cad_pixmap_for_test(doc, W, H, opts, use_cache)
    }

    fn mean_abs_diff(a: &tiny_skia::Pixmap, b: &tiny_skia::Pixmap) -> f64 {
        let sum: u64 = a
            .data()
            .iter()
            .zip(b.data().iter())
            .map(|(x, y)| x.abs_diff(*y) as u64)
            .sum();
        sum as f64 / a.data().len() as f64
    }

    /// 近似一致断言：平均通道差与大差异像素占比双界。
    /// 近似来源见模块文档（半透明混合量化、细线线宽 1.01、重采样柔化）；
    /// 合成图轴线占比远高于真实图纸，属偏严的近似场景。
    fn assert_approx(direct: &tiny_skia::Pixmap, cached: &tiny_skia::Pixmap) {
        let mean = mean_abs_diff(direct, cached);
        let over16 = direct
            .data()
            .chunks_exact(4)
            .zip(cached.data().chunks_exact(4))
            .filter(|(a, b)| (0..4).any(|c| a[c].abs_diff(b[c]) > 16))
            .count();
        let frac = over16 as f64 / (direct.width() * direct.height()) as f64;
        assert!(mean < 0.6, "mean abs diff {mean}");
        assert!(frac < 0.02, "frac pixels diff>16 {frac}");
    }

    #[test]
    fn cached_render_matches_direct_and_second_render_hits() {
        clear_tile_cache();
        let doc = synthetic_doc(3000);
        let opts = base_opts();
        let direct = render(&doc, &opts, false);
        let cached1 = render(&doc, &opts, true);
        let s1 = tile_cache_stats();
        assert!(s1.misses > 0 && s1.cached_tiles > 0, "{s1:?}");
        // ratio=1：与全量直绘近似一致（量化级+细线线宽差异，见模块文档）
        assert_approx(&direct, &cached1);
        // 第二帧全命中且像素与第一帧逐字节一致
        let cached2 = render(&doc, &opts, true);
        let s2 = tile_cache_stats();
        assert_eq!(s2.misses, s1.misses, "second render should not miss");
        assert!(s2.hits > s1.hits);
        assert_eq!(cached1.data(), cached2.data());
    }

    #[test]
    fn pan_and_within_tier_zoom_hit_cross_tier_misses() {
        clear_tile_cache();
        let doc = synthetic_doc(3000);
        render(&doc, &base_opts(), true);
        let s0 = tile_cache_stats();
        // 小平移（约 1px）：可见块集合不变，全命中
        let mut opts = base_opts();
        opts.pan_x_frac = 0.001;
        opts.pan_y_frac = -0.001;
        render(&doc, &opts, true);
        let s1 = tile_cache_stats();
        assert_eq!(s1.misses, s0.misses, "pan should hit: {s0:?} -> {s1:?}");
        // 档内缩放（zoom 1.015，档距约 4.4%）：全命中（可见块为子集）
        let mut opts = base_opts();
        opts.zoom = 1.015;
        render(&doc, &opts, true);
        let s2 = tile_cache_stats();
        assert_eq!(s2.misses, s1.misses, "within-tier zoom should hit");
        // 跨档缩放（zoom 1.3）：新档位块未缓存，产生 miss
        let mut opts = base_opts();
        opts.zoom = 1.3;
        render(&doc, &opts, true);
        let s3 = tile_cache_stats();
        assert!(s3.misses > s2.misses, "cross-tier zoom should miss");
        // 缩回原档位：旧块未被淘汰，重新命中
        render(&doc, &base_opts(), true);
        let s4 = tile_cache_stats();
        assert_eq!(s4.misses, s3.misses, "returning to old tier should hit");
    }

    #[test]
    fn layer_visibility_change_invalidates() {
        clear_tile_cache();
        let mut doc = synthetic_doc(3000);
        let opts = base_opts();
        let before = render(&doc, &opts, true);
        let s0 = tile_cache_stats();
        // 隐藏墙图层：样式哈希变化 -> 新块键 -> miss，且像素与直绘一致（近似）
        doc.layers.get_mut("WALL").unwrap().visible = false;
        let hidden_cached = render(&doc, &opts, true);
        let s1 = tile_cache_stats();
        assert!(s1.misses > s0.misses, "visibility change should miss");
        let hidden_direct = render(&doc, &opts, false);
        assert_approx(&hidden_direct, &hidden_cached);
        assert_ne!(before.data(), hidden_cached.data());
        // 恢复可见：切回旧样式键，未淘汰则命中且像素复原
        doc.layers.get_mut("WALL").unwrap().visible = true;
        let restored = render(&doc, &opts, true);
        let s2 = tile_cache_stats();
        assert_eq!(
            s2.misses, s1.misses,
            "restoring visibility should hit old tiles"
        );
        assert_eq!(before.data(), restored.data());
    }

    #[test]
    fn category_filter_and_content_change_invalidate() {
        clear_tile_cache();
        let mut doc = synthetic_doc(3000);
        let opts = base_opts();
        render(&doc, &opts, true);
        let s0 = tile_cache_stats();
        // 类别筛选变化 -> miss
        let mut filtered = base_opts();
        filtered.category_filter = Some(ComponentCategory::Column);
        let filtered_cached = render(&doc, &filtered, true);
        let s1 = tile_cache_stats();
        assert!(s1.misses > s0.misses, "category filter should miss");
        let filtered_direct = render(&doc, &filtered, false);
        assert_approx(&filtered_direct, &filtered_cached);
        // 图元内容变化 -> 代际清空 -> miss，且新内容生效
        if let CadPrimitive::Line { x2, .. } = &mut doc.primitives[0] {
            *x2 += 500.0;
        }
        render(&doc, &opts, true);
        let s2 = tile_cache_stats();
        assert!(s2.misses > s1.misses, "content change should miss");
        assert_eq!(
            s2.cached_tiles,
            (s0.cached_tiles),
            "cache rebuilt for new content"
        );
    }

    #[test]
    fn highlight_is_dynamic_and_approximates_direct() {
        clear_tile_cache();
        // 较稀疏图纸：密集合成图半透明叠层过多会放大压暗叠加的近似差，
        // 与真实线图不符；600 图元强制走缓存路径验证动态高亮。
        let doc = synthetic_doc(600);
        let plain = render(&doc, &base_opts(), true);
        let s0 = tile_cache_stats();
        // 切换高亮不失效块缓存（动态叠加层）
        let mut hl_opts = base_opts();
        hl_opts.highlight_layer = Some("WALL".into());
        let hl_cached = render(&doc, &hl_opts, true);
        let s1 = tile_cache_stats();
        assert_eq!(s1.misses, s0.misses, "highlight change should hit tiles");
        // 高亮图元琥珀金像素出现、画面确实变化
        let amber = hl_cached
            .data()
            .chunks_exact(4)
            .filter(|p| p[0] > 200 && p[1] > 150 && p[1] < 220 && p[2] < 90)
            .count();
        assert!(amber > 100, "amber highlight pixels {amber}");
        assert_ne!(plain.data(), hl_cached.data());
        // 与烘焙高亮直绘近似（叠加压暗的已知差异，平均差应很小）
        let hl_direct = render(&doc, &hl_opts, false);
        let mean = mean_abs_diff(&hl_direct, &hl_cached);
        assert!(mean < 2.5, "highlight mean abs diff {mean}");
    }

    #[test]
    fn fast_preview_uses_separate_tiles() {
        clear_tile_cache();
        let doc = synthetic_doc(3000);
        render(&doc, &base_opts(), true);
        let s0 = tile_cache_stats();
        let mut fast = base_opts();
        fast.fast_preview = true;
        render(&doc, &fast, true);
        let s1 = tile_cache_stats();
        assert!(s1.misses > s0.misses, "fast preview should miss first time");
        // 松手回全量：旧块仍在，命中
        render(&doc, &base_opts(), true);
        let s2 = tile_cache_stats();
        assert_eq!(s2.misses, s1.misses, "returning to full quality should hit");
    }

    /// 性能冒烟（默认忽略）：cargo test -p gcsp-cad --release tile_cache_perf -- --ignored --nocapture
    #[test]
    #[ignore]
    fn tile_cache_perf_smoke() {
        for n in [5_000usize, 20_000, 50_000] {
            clear_tile_cache();
            let doc = synthetic_doc(n);
            let opts = base_opts();
            let t = std::time::Instant::now();
            render(&doc, &opts, false);
            let direct = t.elapsed();
            let t = std::time::Instant::now();
            render(&doc, &opts, true);
            let miss = t.elapsed();
            let mut pan = base_opts();
            pan.pan_x_frac = 0.01;
            let t = std::time::Instant::now();
            for _ in 0..10 {
                render(&doc, &pan, true);
            }
            let hit = t.elapsed() / 10;
            println!("n={n} direct={direct:?} tile_miss={miss:?} tile_hit_pan={hit:?}");
        }
    }
}
