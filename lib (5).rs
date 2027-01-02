use dxf::Drawing;
use dxf::entities::EntityType;
use dxf::objects::ObjectType;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

mod block_expand;
pub mod geometry;
pub mod layer_assign;
mod pdf;
mod proxy;
pub mod rebar;
pub mod room_face;
pub mod sheet_scope;
pub mod storey_height;
pub mod tie_column;
mod tile_cache;
mod underlay;
pub mod wall_network;

pub use underlay::{MAX_IMAGE_FILE_BYTES, MAX_IMAGE_PIXELS, UNDERLAY_LAYER_NAME, UnderlayImage};

pub use geometry::{
    GeoCandidate, GeoKind, WALL_MERGE_MAX_GAP_M, WallMaterialClass, confidence_band,
    detect_geometry_candidates, geo_group_key_title, is_structural_reference_layer,
    is_suspicious_wall_layer, nearest_geo_candidate, parse_door_window_spec,
};
pub use layer_assign::{
    AssignKind, LayerAssignment, SuspiciousWallReport, apply_suspicious_wall_defaults,
    detect_geometry_candidates_assigned, preselect_assignments,
};
pub use pdf::{
    PdfImportError, TwoPointCalibration, calibrate_from_pixel_distance, calibrate_two_point,
    manual_measure_area_m2, manual_measure_length_m,
};
pub use proxy::tangent_class_label;
pub use rebar::{
    RebarAnnotation, RebarKind, parse_rebar_annotations, rebar_group_key_title,
    rebar_unit_weight_kg_per_m,
};
pub use room_face::{
    ROOM_COVERAGE_WARN_THRESHOLD, RoomCoverageReport, RoomFace, check_room_coverage,
    detect_room_faces, estimate_building_area_m2, is_room_name_noise,
};
pub use sheet_scope::{
    SheetDedupInfo, SheetKind, SheetScope, SheetScopeSource, classify_sheet_kind,
    detect_sheet_frames, duplicate_sheet_groups, filter_doc_to_scope, unclaimed_wall_primitives,
};
pub use storey_height::{storey_height_texts, storey_height_texts_in_scope};
pub use tie_column::{TieColumnLabel, count_tie_column_labels, parse_tie_column_code};
pub use wall_network::{
    WALL_SEGMENT_FRAGMENT_MAX_M, WallNetwork, WallOpening, WallSegment, build_wall_network,
};

/// 一条可计量/可绘制图元（图纸原始坐标）。
///
/// `block_instance` 为来源图块实例索引（`CadDocument.block_instances` 的
/// 下标）：图块展开（beta.15）把块内线/弧/闭合环变换到模型空间后，
/// 每条展开图元都带上所属实例 ID，几何识别与计量据此去重——同一实例
/// 既按 `block_counts` 计数、又由展开几何识别出构件时只计一次（见
/// `geometry::detect_geometry_candidates` 的同实例抑制）。顶层实体为
/// `None`；旧工程文件无此字段时 serde 默认 `None`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CadPrimitive {
    Line {
        layer: String,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        color_idx: i16,
        #[serde(default)]
        block_instance: Option<usize>,
    },
    Polyline {
        layer: String,
        pts: Vec<(f64, f64)>,
        closed: bool,
        color_idx: i16,
        #[serde(default)]
        block_instance: Option<usize>,
    },
    Circle {
        layer: String,
        cx: f64,
        cy: f64,
        r: f64,
        color_idx: i16,
        #[serde(default)]
        block_instance: Option<usize>,
    },
    Arc {
        layer: String,
        cx: f64,
        cy: f64,
        r: f64,
        start_deg: f64,
        end_deg: f64,
        color_idx: i16,
        #[serde(default)]
        block_instance: Option<usize>,
    },
}

impl CadPrimitive {
    pub fn layer(&self) -> &str {
        match self {
            Self::Line { layer, .. }
            | Self::Polyline { layer, .. }
            | Self::Circle { layer, .. }
            | Self::Arc { layer, .. } => layer,
        }
    }
    /// 来源图块实例索引（见枚举文档）；顶层实体/旧工程为 `None`。
    pub fn block_instance(&self) -> Option<usize> {
        match self {
            Self::Line { block_instance, .. }
            | Self::Polyline { block_instance, .. }
            | Self::Circle { block_instance, .. }
            | Self::Arc { block_instance, .. } => *block_instance,
        }
    }
    pub fn set_block_instance(&mut self, instance: Option<usize>) {
        match self {
            Self::Line { block_instance, .. }
            | Self::Polyline { block_instance, .. }
            | Self::Circle { block_instance, .. }
            | Self::Arc { block_instance, .. } => *block_instance = instance,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClosedRegionItem {
    pub layer: String,
    pub area_raw: f64,
    pub perimeter_raw: f64,
    /// 闭合环中心（图纸坐标），画布编号徽章与点击拾取用；旧工程文件无此字段时为 (0,0)，恢复时回填
    #[serde(default)]
    pub center: (f64, f64),
    /// 闭合环范围 (min_x, min_y, max_x, max_y)，定位缩放用
    #[serde(default)]
    pub bounds: (f64, f64, f64, f64),
    /// 来源图块实例索引（块内闭合环展开而来时为 Some，见
    /// `CadPrimitive::block_instance`）；与图块计数计量时据此防重复。
    /// 旧工程文件无此字段时为 None。
    #[serde(default)]
    pub block_instance: Option<usize>,
}

impl ClosedRegionItem {
    pub fn new(
        layer: String,
        area_raw: f64,
        perimeter_raw: f64,
        center: (f64, f64),
        bounds: (f64, f64, f64, f64),
    ) -> Self {
        Self {
            layer,
            area_raw,
            perimeter_raw,
            center,
            bounds,
            block_instance: None,
        }
    }
    pub fn with_block_instance(mut self, block_instance: Option<usize>) -> Self {
        self.block_instance = block_instance;
        self
    }
    pub fn has_geometry(&self) -> bool {
        (self.bounds.2 - self.bounds.0).abs() > 1e-9 || (self.bounds.3 - self.bounds.1).abs() > 1e-9
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum LayerSemantic {
    #[default]
    Quantifiable, // 可计量几何/图块
    NonQuantifiable, // 文字/标注/尺寸/辅助线（默认不参与算量）
}

/// 图纸单位（scale）的来源：界面据此提示「已确认 / 请确认」。
/// dxf crate 的 Header 不暴露 $INSUNITS（0.6.2 全源码无此字段），
/// 导入时文本扫描 DXF HEADER 段取得；无该变量或为 0（无单位）时按图幅推断。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum UnitSource {
    /// DXF header $INSUNITS 明确声明
    Insunits,
    /// 无声明，按图纸范围推断（待用户确认，见 uncertain_items）
    #[default]
    Inferred,
    /// 用户手动设置（set_manual_scale / set_manual_unit）
    Manual,
}
impl UnitSource {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Insunits => "$INSUNITS",
            Self::Inferred => "推断",
            Self::Manual => "手动",
        }
    }
}

/// 常用图纸单位：手动设置比例时供界面下拉/按钮用。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum DrawingUnit {
    Millimeter,
    Centimeter,
    Meter,
    Inch,
    Foot,
}
impl DrawingUnit {
    /// 图纸单位 -> 米 的换算系数
    pub fn scale_to_m(&self) -> f64 {
        match self {
            Self::Millimeter => 0.001,
            Self::Centimeter => 0.01,
            Self::Meter => 1.0,
            Self::Inch => 0.0254,
            Self::Foot => 0.3048,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::Millimeter => "mm",
            Self::Centimeter => "cm",
            Self::Meter => "m",
            Self::Inch => "inch",
            Self::Foot => "ft",
        }
    }
    pub fn all() -> [Self; 5] {
        [
            Self::Millimeter,
            Self::Centimeter,
            Self::Meter,
            Self::Inch,
            Self::Foot,
        ]
    }
}

/// 一个图块插入实例。索引即其在 CadDocument.block_instances 中的位置，
/// 图块计数排除（count_blocks）按此索引或按位置 (x, y) 进行。
///
/// beta.15 图块展开后，实例包含：顶层 INSERT、阵列插入（MINSERT）的
/// 每个阵列元素、以及嵌套块内的 INSERT（`x, y` 为变换到模型空间的
/// 插入点）。`parent_instance` 为包含它的外层实例索引（顶层为 None），
/// `depth` 为嵌套深度（顶层 1，上限 `MAX_BLOCK_EXPAND_DEPTH`）。
/// 展开图元/闭合环/文字以实例索引标记来源（`block_instance` 字段），
/// 计量时同一实例只计一次。旧工程文件无新字段时 parent=None、depth=0
/// （未知）。注意：嵌套实例与外层实例都会出现在计数中，界面若按块名
/// 映射计量，应优先用叶子/目标块名，避免外层+内层双计。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BlockInstance {
    pub layer: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub parent_instance: Option<usize>,
    #[serde(default)]
    pub depth: usize,
}

/// 图块展开嵌套深度上限（顶层 INSERT 为第 1 层）：超过的 INSERT 只计数
/// 不再展开，防自引用/循环块无限递归（诊断 `skipped_block_depth_count`）。
pub const MAX_BLOCK_EXPAND_DEPTH: usize = 8;

/// 构件类别：按图层名关键词识别墙/混凝土墙/柱/梁/门窗/轴线/标注，
/// 画布按类别着色、筛选，右侧列表按类别分组，闭合环标注类别。
/// beta.29：混凝土墙（剪力墙/核心筒等）单列 `ConcreteWall` 与
/// 砌体墙 `Wall` 区分计量；凡「是否墙类」的判定请用
/// [`ComponentCategory::is_wall`]（含两者），勿只比 `Wall`。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ComponentCategory {
    Wall,         // 墙体（砌体墙等普通墙）
    ConcreteWall, // 混凝土墙（剪力墙/核心筒，beta.29）
    Column,       // 柱子
    Beam,         // 梁
    DoorWindow,   // 门窗
    Axis,         // 轴线/轴网
    Annotation,   // 标注/文字/尺寸
    Other,        // 其他
}

impl ComponentCategory {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Wall => "墙体",
            Self::ConcreteWall => "混凝土墙",
            Self::Column => "柱子",
            Self::Beam => "梁",
            Self::DoorWindow => "门窗",
            Self::Axis => "轴线",
            Self::Annotation => "标注",
            Self::Other => "其他",
        }
    }
    /// 画布着色 (r,g,b)：墙橙红、柱品红最醒目，轴线/标注压暗
    pub fn color_rgb(&self) -> (u8, u8, u8) {
        match self {
            Self::Wall => (255, 122, 26),
            // 混凝土墙深红，与普通墙橙红区分但同属暖色墙系
            Self::ConcreteWall => (220, 38, 38),
            Self::Column => (255, 45, 149),
            Self::Beam => (56, 189, 248),
            Self::DoorWindow => (74, 222, 128),
            Self::Axis => (100, 116, 139),
            Self::Annotation => (120, 130, 145),
            Self::Other => (203, 213, 225),
        }
    }
    /// 是否墙类（普通墙或混凝土墙）：墙线统计、未认领标红、
    /// 几何墙置信度加成等「墙」判定统一走此口径。
    pub fn is_wall(&self) -> bool {
        matches!(self, Self::Wall | Self::ConcreteWall)
    }
    pub fn all() -> [Self; 8] {
        [
            Self::Wall,
            Self::ConcreteWall,
            Self::Column,
            Self::Beam,
            Self::DoorWindow,
            Self::Axis,
            Self::Annotation,
            Self::Other,
        ]
    }
}

/// 按图层名识别构件类别。顺序：轴线/强标注优先（避免「墙标注」
/// 误判为墙），再门窗、柱、梁、混凝土墙、砖砌体/普通墙
/// （混凝土柱/梁先被柱/梁截获，剪力墙/核心筒不落入普通墙；
/// 混凝土墙优先于砖砌体，如「混凝土填充墙」仍判混凝土墙，
/// 但「混凝土砌块/加气混凝土砌块」是砌块砌体判普通墙）。
/// beta.32：砖/砌体/砌块/填充墙/隔墙/内墙/外墙等判 `Wall`；
/// 「填充」是弱标注词——「填充墙」不得被标注填充抢先，
/// 纯「填充/填充图案/图案填充」仍判标注（墙后弱标注兜底）。
/// 中文用包含匹配；英文长词包含匹配；短代码（KZ/GZ/MC/KL 等）
/// 按分词前缀匹配，避免误伤（如 "SKETCH" 含 K...）。
///
/// beta.29 A8：外部参照/天正复合图层名形如「参照名$0$WALL」
/// 「建筑$0$[WALL]」，只取 `$0$` 后末段判读——参照名前缀里的
/// 关键词（如「墙体参照$0$AXIS」）不得污染本层类别；末段含
/// `[WALL]` 等括号包裹名仍可识别（包含/分词匹配天然容忍）。
pub fn classify_layer_category(layer_name: &str) -> ComponentCategory {
    let layer_name = layer_name.rsplit("$0$").next().unwrap_or(layer_name);
    let up = layer_name.to_ascii_uppercase();
    let has_cn = |keys: &[&str]| keys.iter().any(|k| layer_name.contains(k));
    let has_word = |keys: &[&str]| keys.iter().any(|k| up.contains(k));
    // 分词：按非字母数字切分，短代码匹配 token 本身或 token 以代码+数字开头（如 KZ1、MC-2）
    let tokens: Vec<&str> = up
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let has_code = |codes: &[&str]| {
        tokens.iter().any(|t| {
            codes.iter().any(|c| {
                *t == *c
                    || (t.starts_with(c)
                        && t[c.len()..]
                            .chars()
                            .next()
                            .map(|ch| ch.is_ascii_digit())
                            .unwrap_or(false))
            })
        })
    };

    if has_cn(&["轴线", "轴网", "轴号"]) || has_word(&["AXIS", "GRID"]) || has_code(&["AX", "ZW"])
    {
        return ComponentCategory::Axis;
    }
    // 强标注优先于一切构件词（「填充墙标注/砖墙标注」仍是标注）；
    // 「填充」不在此列：它与「墙」连用是填充墙（砌体墙），
    // 单独出现才是填充图案，见函数末尾弱标注兜底。
    if has_cn(&[
        "标注",
        "文字",
        "尺寸",
        "说明",
        "图框",
        "引注",
        "标高",
        "图案",
        // 「墙体/墙面填充」是墙面填充图案（旧口径标注），
        // 与「填充墙」（砌体墙，词序相反）区分
        "墙体填充",
        "墙面填充",
        "墙填充",
    ]) || has_word(&[
        "DIM",
        "TEXT",
        "NOTE",
        "ANNO",
        "TITLE",
        "FRAME",
        "HATCH",
        "DEFPOINTS",
        "LEADER",
    ]) || has_code(&["TXT", "BZ"])
    {
        return ComponentCategory::Annotation;
    }
    if has_cn(&["门窗", "门", "窗"])
        || has_word(&["DOOR", "WINDOW", "MENCHUANG"])
        || has_code(&["MC", "MEN", "CHUANG"])
    {
        return ComponentCategory::DoorWindow;
    }
    if has_cn(&["柱"])
        || has_word(&["COLUMN", "COLU", "ZHU"])
        || has_code(&["KZ", "GZ", "LZ", "XZ", "ZZ", "COL"])
    {
        return ComponentCategory::Column;
    }
    if has_cn(&["梁"]) || has_word(&["BEAM", "LIANG"]) || has_code(&["KL", "WKL", "LL", "XL", "GL"])
    {
        return ComponentCategory::Beam;
    }
    // 砌体材料词（beta.32）：砖/砌体/砌块是砌筑材料而非现浇
    // 混凝土——「混凝土砌块/加气混凝土砌块/混凝土砖」不得被
    // 下面的混凝土词抢判混凝土墙；但剪力墙/核心筒等强混凝土
    // 墙词仍优先（见 strong_concrete_wall）。
    let masonry_material = has_cn(&["砖", "砌体", "砌块", "加气块"])
        || has_word(&["BRICK", "MASONRY", "BLOCKWALL", "CONCRETEBLOCK"])
        || (has_word(&["BLOCK"]) && (has_word(&["CONCRETE"]) || has_code(&["CONC"])))
        || has_code(&["CMU"]);
    // 混凝土墙（beta.29）：剪力墙/核心筒/混凝土/砼/SHEAR 等，
    // 优先于砖砌体（「混凝土填充墙」判混凝土墙）；
    // 「混凝土板/基础/垫层」是水平构件不是墙，排除后落 Other。
    // CORE/CONC 用分词匹配，避免 SCORE 等含 CORE 子串误伤。
    let strong_concrete_wall = (has_cn(&["剪力墙", "核心筒", "筒体"])
        && !has_cn(&["板", "基础", "垫层"]))
        || has_word(&["SHEAR", "COREWALL", "RCWALL", "JIANLIQIANG"])
        || has_code(&["CORE"]);
    if strong_concrete_wall
        || (!masonry_material
            && ((has_cn(&["混凝土", "砼"]) && !has_cn(&["板", "基础", "垫层"]))
                || has_word(&["CONCRETE", "HUNNINGTU"])
                || has_code(&["CONC"])))
    {
        return ComponentCategory::ConcreteWall;
    }
    // 砖砌体/普通墙（beta.32）：砖/砌体/砌块/填充墙/隔墙/内墙/
    // 外墙等无「墙」字或含「填充」也判墙；「砖基础/砌体垫层」
    // 无墙字时是基础/垫层不判墙（有墙字的「基础墙」仍判墙，
    // 与既有口径一致）。砖柱/砌体柱已先被柱截获。
    let masonry_cn = has_cn(&[
        "砖",
        "砌体",
        "砌块",
        "加气块",
        "砌筑",
        "填充墙",
        "隔墙",
        "内墙",
        "外墙",
    ]);
    let wall_cn = has_cn(&["墙"]) || (masonry_cn && !has_cn(&["基础", "垫层", "地沟", "烟囱"]));
    let wall_en = has_word(&[
        "WALL",
        "QIANG",
        "BRICK",
        "MASONRY",
        "INFILL",
        "PARTITION",
        "BLOCKWALL",
        "CONCRETEBLOCK",
        "QITI",
        "ZHUAN",
    ]) || (has_word(&["BLOCK"]) && (has_word(&["CONCRETE"]) || has_code(&["CONC"])))
        || has_code(&["QT", "JQ", "NQ", "WQ", "GQ", "TCQ", "ZQ", "CMU"]);
    if wall_cn || wall_en {
        return ComponentCategory::Wall;
    }
    // 弱标注兜底：「填充」未与墙连用（纯填充/填充线/填充物）
    // 是填充图案，仍判标注，不参与算量。
    if has_cn(&["填充"]) {
        return ComponentCategory::Annotation;
    }
    ComponentCategory::Other
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LayerStat {
    pub layer_name: String,
    pub entity_count: usize,
    pub text_count: usize,
    pub total_length_raw: f64,
    pub closed_regions: Vec<ClosedRegionItem>,
    pub block_counts: BTreeMap<String, usize>,
    pub visible: bool,
    #[serde(default)]
    pub semantic: LayerSemantic,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ImportDiagnostics {
    pub geometry_count: usize,
    pub closed_count: usize,
    pub block_count: usize,
    pub text_count: usize,
    pub ignored_layer_count: usize,
    pub unsupported_count: usize,
    /// ACAD_PROXY_ENTITY 代理实体数（天正等自定义实体在无插件时的代理图形），
    /// 这类实体不产生可计量几何，旧文件默认 0
    #[serde(default)]
    pub proxy_entity_count: usize,
    /// ACAD_PROXY_OBJECT 代理对象数，旧文件默认 0
    #[serde(default)]
    pub proxy_object_count: usize,
    /// DXF CLASSES 段登记的自定义类（天正/专业软件对象类），旧文件默认空
    #[serde(default)]
    pub custom_classes: Vec<CustomClassInfo>,
    /// 代理/自定义对象警告文案（含 LCZH 处理指引），无则 None；旧文件默认 None
    #[serde(default)]
    pub proxy_warning: Option<String>,
    /// 从代理图形提取出的可计量图形条数（多段线 + 文字，图层带「-代理提取」
    /// 后缀）；DWG 内置转换注入或 DXF 代理实体组码 310 解码。旧文件默认 0
    #[serde(default)]
    pub proxy_extracted_count: usize,
    /// 仍丢失的构件类型名（中文映射，如「墙体(TCH_WALL)」），
    /// 这些类型未能从代理图形提取、可能漏量，需 LCZH 转 T3。旧文件默认空
    #[serde(default)]
    pub proxy_lost_types: Vec<String>,
    /// 图块展开产生的图元数（beta.15：块内线/多段线/圆/弧变换到模型
    /// 空间后的条数，已含在 geometry_count/primitives 中）。旧文件默认 0
    #[serde(default)]
    pub expanded_block_primitive_count: usize,
    /// 图块展开产生的文字数（块内 TEXT/MTEXT/属性，已含在 text_count 中）
    #[serde(default)]
    pub expanded_block_text_count: usize,
    /// 跳过的图纸空间（paper space）实体数：不参与模型空间计量
    #[serde(default)]
    pub skipped_paper_space_count: usize,
    /// 跳过的冻结图层实体数（LAYER flags bit1）
    #[serde(default)]
    pub skipped_frozen_layer_count: usize,
    /// 跳过的关闭（off）图层实体数（LAYER 颜色组码 62 为负）
    #[serde(default)]
    pub skipped_off_layer_count: usize,
    /// 超过展开深度上限（`MAX_BLOCK_EXPAND_DEPTH`，含循环引用）而
    /// 只计数未展开的 INSERT 实例数
    #[serde(default)]
    pub skipped_block_depth_count: usize,
    /// 找不到块定义（外部参照未绑定/定义缺失）而只计数未展开的
    /// INSERT 实例数
    #[serde(default)]
    pub unresolved_block_count: usize,
    /// 跳过的不可见实体数（组码 60=1）
    #[serde(default)]
    pub skipped_invisible_entity_count: usize,
    /// 因展开总量预算（防阵列/嵌套爆炸）而只计数未展开的 INSERT 实例数
    #[serde(default)]
    pub skipped_block_expansion_limit_count: usize,
}

/// DXF CLASSES 段一条自定义类登记。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct CustomClassInfo {
    /// DXF 记录名，如 "TCH_WALL" 类天正实体名
    pub record_name: String,
    /// C++ 类名
    pub class_name: String,
    /// 应用名，如 "Tangent" / "TArch"
    pub application_name: String,
    /// 该类实例数（CLASSES 段登记值）
    pub instance_count: usize,
    /// 是否实体类（派生自 AcDbEntity）
    pub is_entity: bool,
    /// 是否疑似天正类（名称含 TANGENT/天正/TARCH/TCH_/TDB 等标记）
    pub is_tangent_like: bool,
}

/// 代理/自定义对象检测结果（导入诊断的聚合视图，界面提示用）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ProxyDetection {
    pub proxy_entity_count: usize,
    pub proxy_object_count: usize,
    pub custom_classes: Vec<CustomClassInfo>,
    /// 是否疑似天正图纸（天正类登记或代理对象）
    pub tangent_like: bool,
    /// 警告文案（含 LCZH 指引），无代理/自定义对象时为 None
    pub warning: Option<String>,
    /// 已从代理图形提取的可计量图形条数（多段线 + 文字）
    #[serde(default)]
    pub proxy_extracted_count: usize,
    /// 仍丢失的构件类型名（中文映射），需 LCZH 转 T3
    #[serde(default)]
    pub proxy_lost_types: Vec<String>,
}

impl ProxyDetection {
    pub fn total_proxy_count(&self) -> usize {
        self.proxy_entity_count + self.proxy_object_count
    }
    pub fn has_proxy(&self) -> bool {
        self.total_proxy_count() > 0
    }
    /// 是否需要提示用户处理（有代理对象，或有带实例的自定义实体类）
    pub fn needs_attention(&self) -> bool {
        self.warning.is_some()
    }
}

/// 类名/应用名是否疑似天正（Tangent/TArch）自定义对象。
/// 标记：TANGENT、TARCH、天正，或记录名以 TCH_/TDB 开头（天正实体/对象类前缀）。
pub fn is_tangent_like_class(record_name: &str, class_name: &str, application_name: &str) -> bool {
    let hay = format!("{record_name} {class_name} {application_name}").to_ascii_uppercase();
    if hay.contains("TANGENT")
        || hay.contains("TARCH")
        || application_name.contains("天正")
        || record_name.contains("天正")
        || class_name.contains("天正")
    {
        return true;
    }
    let rec = record_name.trim().to_ascii_uppercase();
    let cls = class_name.trim().to_ascii_uppercase();
    rec.starts_with("TCH_")
        || rec.starts_with("TCH") && rec.len() > 3 && rec[3..].starts_with('_')
        || cls.starts_with("TDB")
        || rec.starts_with("TDB")
}

/// 生成代理/自定义对象警告文案；无代理且无带实例的自定义类时返回 None。
/// 天正类/代理对象给出 LCZH 转 T3 的明确处理指引。
/// 未做代理图形提取时的兼容入口，等价于
/// `proxy_warning_text_with_extraction(.., 0, &[])`。
pub fn proxy_warning_text(
    proxy_entity_count: usize,
    proxy_object_count: usize,
    custom_classes: &[CustomClassInfo],
) -> Option<String> {
    proxy_warning_text_with_extraction(
        proxy_entity_count,
        proxy_object_count,
        custom_classes,
        0,
        &[],
    )
}

/// 带代理图形提取结果的警告文案：
/// - 已提取且无丢失：提示已提取 N 个代理图形可计量、原始参数未保留；
/// - 已提取但仍有丢失类型：已提取 N 个可计量、仍丢失 X 类需 LCZH；
/// - 未提取：原有漏量警告 + 丢失类型清单 + LCZH 指引。
pub fn proxy_warning_text_with_extraction(
    proxy_entity_count: usize,
    proxy_object_count: usize,
    custom_classes: &[CustomClassInfo],
    proxy_extracted_count: usize,
    proxy_lost_types: &[String],
) -> Option<String> {
    let tangent_classes: Vec<&CustomClassInfo> = custom_classes
        .iter()
        .filter(|c| c.is_tangent_like)
        .collect();
    let custom_with_instances: Vec<&CustomClassInfo> = custom_classes
        .iter()
        .filter(|c| c.instance_count > 0)
        .collect();
    let total_proxy = proxy_entity_count + proxy_object_count;
    if total_proxy == 0
        && custom_with_instances.is_empty()
        && proxy_extracted_count == 0
        && proxy_lost_types.is_empty()
    {
        return None;
    }
    if proxy_extracted_count > 0 && proxy_lost_types.is_empty() {
        return Some(format!(
            "已提取 {proxy_extracted_count} 个代理图形（天正等自定义实体）转为可计量多段线/文字（图层带「-代理提取」后缀）；原始构件参数（墙厚/高度等）未保留，计量前请核对轮廓，如需完整构件信息请在天正中输入 LCZH 转 T3 后重新导入。"
        ));
    }
    let mut parts: Vec<String> = Vec::new();
    if proxy_entity_count > 0 {
        parts.push(format!(
            "{proxy_entity_count} 个代理实体(ACAD_PROXY_ENTITY)"
        ));
    }
    if proxy_object_count > 0 {
        parts.push(format!(
            "{proxy_object_count} 个代理对象(ACAD_PROXY_OBJECT)"
        ));
    }
    if !custom_with_instances.is_empty() && proxy_lost_types.is_empty() {
        let names: Vec<String> = custom_with_instances
            .iter()
            .take(5)
            .map(|c| format!("{}×{}", c.record_name, c.instance_count))
            .collect();
        parts.push(format!(
            "{} 类自定义对象（{}）",
            custom_with_instances.len(),
            names.join("、")
        ));
    }
    let lost_desc = format!(
        "仍丢失 {} 类构件（{}）",
        proxy_lost_types.len(),
        proxy_lost_types.join("、")
    );
    let head = if proxy_extracted_count > 0 {
        format!(
            "已提取 {proxy_extracted_count} 个代理图形可计量；{lost_desc}，这类对象不产生可计量几何，可能漏量"
        )
    } else if !proxy_lost_types.is_empty() {
        format!(
            "检测到{}，{lost_desc}，这类对象不产生可计量几何，可能漏量（墙/门窗等可能缺失）",
            parts.join("、")
        )
    } else {
        format!(
            "检测到{}，这类对象不产生可计量几何，可能漏量（墙/门窗等可能缺失）",
            parts.join("、")
        )
    };
    if !tangent_classes.is_empty() || total_proxy > 0 || proxy_extracted_count > 0 {
        Some(format!(
            "{head}。处理办法：在天正建筑中打开该图纸，输入 LCZH（另存旧版/图形导出）转成 T3 格式 DXF 后重新导入；或在 AutoCAD 中加载天正插件后另存 DXF。"
        ))
    } else {
        Some(format!(
            "{head}。处理办法：在原专业软件中将其分解/导出为标准几何（DXF）后重新导入。"
        ))
    }
}

/// 文本扫描 DXF 中的代理标记（解析器可能丢弃代理实体时的兜底计数）：
/// 返回 (ACAD_PROXY_ENTITY 行数, ACAD_PROXY_OBJECT 行数)，按整行精确匹配。
pub fn scan_dxf_text_for_proxy(text: &str) -> (usize, usize) {
    let mut entity = 0usize;
    let mut object = 0usize;
    for line in text.lines() {
        match line.trim() {
            "ACAD_PROXY_ENTITY" => entity += 1,
            "ACAD_PROXY_OBJECT" => object += 1,
            _ => {}
        }
    }
    (entity, object)
}

/// 从已解析 DXF 汇总代理检测：代理实体/对象计数 + CLASSES 自定义类登记。
fn detect_proxy_objects(drawing: &Drawing) -> ProxyDetection {
    let proxy_entity_count = drawing
        .entities()
        .filter(|e| matches!(e.specific, EntityType::ProxyEntity(_)))
        .count();
    let proxy_object_count = drawing
        .objects()
        .filter(|o| matches!(o.specific, ObjectType::AcadProxyObject(_)))
        .count();
    let custom_classes: Vec<CustomClassInfo> = drawing
        .classes
        .iter()
        .map(|c| CustomClassInfo {
            record_name: c.record_name.clone(),
            class_name: c.class_name.clone(),
            application_name: c.application_name.clone(),
            instance_count: c.instance_count,
            is_entity: c.is_entity,
            is_tangent_like: is_tangent_like_class(
                &c.record_name,
                &c.class_name,
                &c.application_name,
            ),
        })
        .collect();
    let tangent_like = custom_classes.iter().any(|c| c.is_tangent_like)
        || proxy_entity_count + proxy_object_count > 0;
    let proxy_lost_types = proxy::lost_type_labels(
        custom_classes
            .iter()
            .filter(|c| c.instance_count > 0)
            .map(|c| c.record_name.as_str()),
    );
    let warning = proxy_warning_text_with_extraction(
        proxy_entity_count,
        proxy_object_count,
        &custom_classes,
        0,
        &proxy_lost_types,
    );
    ProxyDetection {
        proxy_entity_count,
        proxy_object_count,
        custom_classes,
        tangent_like,
        warning,
        proxy_extracted_count: 0,
        proxy_lost_types,
    }
}

/// 一条图纸文字（DXF TEXT/MTEXT、PDF 文字）：内容 + 插入点（图纸坐标）。
/// 平法标注解析（rebar 模块）与文字定位都以此为输入。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CadTextItem {
    pub layer: String,
    pub text: String,
    pub x: f64,
    pub y: f64,
    /// 来源图块实例索引（块内文字/属性展开而来时为 Some）；旧文件为 None
    #[serde(default)]
    pub block_instance: Option<usize>,
}

/// 文字条数上限，防异常图纸文字爆炸拖垮工程文件（超限后只计数不存内容）
pub const MAX_CAD_TEXT_ITEMS: usize = 20_000;

/// 清理 DXF 文字内容：%%C→Φ、%%D→°、%%P→±、%%%→%；
/// MTEXT 格式码简化处理：\P 换行、{\f...;} 等字体/颜色/高度码去掉、
/// \S 分式保留内容、\{ \} \\ \~ 还原、\U+XXXX 解码、分组花括号去掉。
/// 修复 UTF-8 文字被按 WINDOWS_1252/Latin1 误读的乱码（dxf crate 对
/// R2007 前 DXF 默认 1252 解码）：字符全在 Latin1/1252 特殊集内、且按
/// 原字节重组后是合法 UTF-8 多字节时，还原为正确文本；否则原样返回。
fn repair_utf8_mojibake(raw: &str) -> String {
    const CP1252_SPECIALS: &[(char, u8)] = &[
        ('€', 0x80),
        ('‚', 0x82),
        ('ƒ', 0x83),
        ('„', 0x84),
        ('…', 0x85),
        ('†', 0x86),
        ('‡', 0x87),
        ('ˆ', 0x88),
        ('‰', 0x89),
        ('Š', 0x8A),
        ('‹', 0x8B),
        ('Œ', 0x8C),
        ('Ž', 0x8E),
        ('\u{2018}', 0x91),
        ('\u{2019}', 0x92),
        ('\u{201C}', 0x93),
        ('\u{201D}', 0x94),
        ('•', 0x95),
        ('–', 0x96),
        ('—', 0x97),
        ('˜', 0x98),
        ('™', 0x99),
        ('š', 0x9A),
        ('›', 0x9B),
        ('œ', 0x9C),
        ('ž', 0x9E),
        ('Ÿ', 0x9F),
    ];
    let mut bytes: Vec<u8> = Vec::with_capacity(raw.len());
    for c in raw.chars() {
        if (c as u32) <= 0xFF {
            bytes.push(c as u8);
        } else if let Some((_, b)) = CP1252_SPECIALS.iter().find(|(ch, _)| *ch == c) {
            bytes.push(*b);
        } else {
            return raw.to_string(); // 含真 Unicode 字符，不是这类乱码
        }
    }
    if !bytes.iter().any(|b| *b >= 0xC2) {
        return raw.to_string();
    }
    match std::str::from_utf8(&bytes) {
        Ok(s) if s != raw => s.to_string(),
        _ => raw.to_string(),
    }
}

pub fn clean_cad_text(raw: &str) -> String {
    let repaired = repair_utf8_mojibake(raw);
    let src: Vec<char> = repaired.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < src.len() {
        let c = src[i];
        if c == '%' && i + 2 < src.len() && src[i + 1] == '%' {
            match src[i + 2] {
                'C' | 'c' => {
                    out.push('Φ');
                    i += 3;
                    continue;
                }
                'D' | 'd' => {
                    out.push('°');
                    i += 3;
                    continue;
                }
                'P' | 'p' => {
                    out.push('±');
                    i += 3;
                    continue;
                }
                '%' => {
                    out.push('%');
                    i += 3;
                    continue;
                }
                'O' | 'o' | 'U' | 'u' => {
                    i += 3;
                    continue;
                } // 上/下划线开关
                _ => {}
            }
        }
        if c == '\\' && i + 1 < src.len() {
            let n = src[i + 1];
            match n {
                'P' => {
                    out.push('\n');
                    i += 2;
                    continue;
                }
                '~' => {
                    out.push(' ');
                    i += 2;
                    continue;
                }
                '\\' | '{' | '}' => {
                    out.push(n);
                    i += 2;
                    continue;
                }
                'L' | 'l' | 'O' | 'o' | 'K' | 'k' => {
                    i += 2;
                    continue;
                } // 下划线/上划线/删除线开关
                'U' | 'u'
                    if i + 6 < src.len()
                        && src[i + 2] == '+'
                        && src[i + 3..i + 7].iter().all(|h| h.is_ascii_hexdigit()) =>
                {
                    let hex: String = src[i + 3..i + 7].iter().collect();
                    if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                    i += 7;
                    continue;
                }
                // \S分式;：保留内容（# 为斜杠式分式分隔，统一成 /）
                'S' => {
                    let mut j = i + 2;
                    while j < src.len() && src[j] != ';' {
                        out.push(if src[j] == '#' { '/' } else { src[j] });
                        j += 1;
                    }
                    i = if j < src.len() { j + 1 } else { j };
                    continue;
                }
                // \f字体; \F字体; \C颜色; \H高度; \W宽度; \Q倾斜; \T字距; \A对齐; \p段落;
                'f' | 'F' | 'C' | 'H' | 'W' | 'Q' | 'T' | 'A' | 'p' => {
                    let mut j = i + 2;
                    // 找分号结尾；无分号时只跳过紧跟的参数字符（数字/./x/+-）
                    while j < src.len() && src[j] != ';' && j - i <= 64 {
                        j += 1;
                    }
                    if j < src.len() && src[j] == ';' {
                        i = j + 1;
                    } else {
                        let mut k = i + 2;
                        while k < src.len()
                            && (src[k].is_ascii_digit()
                                || matches!(src[k], '.' | 'x' | 'X' | '+' | '-'))
                        {
                            k += 1;
                        }
                        i = k;
                    }
                    continue;
                }
                _ => {
                    i += 1;
                    continue;
                } // 未知转义：丢反斜杠，保留后字
            }
        }
        if c == '{' || c == '}' {
            i += 1; // MTEXT 分组括号
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.trim().to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CadDocument {
    pub display_name: String,
    pub source_sha256: String,
    pub primitives: Vec<CadPrimitive>,
    pub layers: BTreeMap<String, LayerStat>,
    /// 全图范围（含远处离群图元/图框），保留原始信息
    pub bounds: (f64, f64, f64, f64),
    /// 主体图纸范围（稳健裁剪离群图元后），画布默认显示范围；旧工程文件为 None，恢复时现算
    #[serde(default)]
    pub view_bounds: Option<(f64, f64, f64, f64)>,
    pub raw_entity_count: usize,
    pub diagnostics: ImportDiagnostics,
    pub note: String,
    /// 图纸单位 -> 米 的换算系数（mm 图纸 0.001、m 图纸 1.0）。
    /// 旧工程文件无此字段时默认 0.001（与旧版界面默认 mm→m 一致）。
    #[serde(default = "default_unit_scale")]
    pub scale: f64,
    /// scale 的来源：$INSUNITS / 推断 / 手动；旧文件默认为推断（待确认）
    #[serde(default)]
    pub unit_source: UnitSource,
    /// 单位名（"mm"/"m"/"cm"/"inch"…），界面展示用；旧文件默认为 "mm"
    #[serde(default = "default_unit_label")]
    pub unit_label: String,
    /// $INSUNITS 原始代码（4=mm、6=m…），无声明时为 None
    #[serde(default)]
    pub insunits_code: Option<i32>,
    /// 图块插入实例（含位置），计数排除用；旧文件为空，
    /// 此时 count_blocks 退回 LayerStat.block_counts 汇总（不可按位置排除）
    #[serde(default)]
    pub block_instances: Vec<BlockInstance>,
    /// 图纸文字内容+插入点（DXF TEXT/MTEXT、PDF 文字，上限 MAX_CAD_TEXT_ITEMS）；
    /// 平法标注解析输入。旧工程文件无此字段时为空。
    #[serde(default)]
    pub text_items: Vec<CadTextItem>,
    /// 图片底图（PNG/JPG 导入或扫描/矢量 PDF 提取的最大图片，PNG base64
    /// 内嵌）：渲染时衬在图元之下供校准描量。旧工程文件无此字段时为 None。
    #[serde(default)]
    pub underlay: Option<UnderlayImage>,
}

fn default_unit_scale() -> f64 {
    0.001
}
fn default_unit_label() -> String {
    "mm".to_string()
}

impl CadDocument {
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| format!("序列化图纸失败: {e}"))
    }
    pub fn from_json(s: &str) -> Result<Self, String> {
        let mut doc: Self = serde_json::from_str(s).map_err(|e| format!("恢复图纸失败: {e}"))?;
        doc.backfill_geometry();
        Ok(doc)
    }

    /// 旧版 .gcsp 里闭合环没有中心/范围、也没有 view_bounds：从图元现算回填，
    /// 这样老工程打开后编号徽章、点击拾取、定位缩放同样可用。
    pub fn backfill_geometry(&mut self) {
        if self.view_bounds.is_none() {
            // 纯底图图纸（图片/扫描 PDF）无图元：显示范围即底图范围
            self.view_bounds = Some(match (&self.underlay, self.primitives.is_empty()) {
                (Some(u), true) => u.bounds,
                _ => robust_view_bounds(&self.primitives, self.bounds),
            });
        }
        // 按图层收集闭合图元几何（顺序与导入时一致）
        let mut geom_by_layer: BTreeMap<String, Vec<((f64, f64), (f64, f64, f64, f64))>> =
            BTreeMap::new();
        for prim in &self.primitives {
            match prim {
                CadPrimitive::Polyline {
                    layer,
                    pts,
                    closed: true,
                    ..
                } if pts.len() >= 3 => {
                    geom_by_layer
                        .entry(layer.clone())
                        .or_default()
                        .push((polygon_centroid(pts), points_bounds(pts)));
                }
                CadPrimitive::Circle {
                    layer, cx, cy, r, ..
                } => {
                    geom_by_layer
                        .entry(layer.clone())
                        .or_default()
                        .push(((*cx, *cy), (cx - r, cy - r, cx + r, cy + r)));
                }
                _ => {}
            }
        }
        for (lname, stat) in self.layers.iter_mut() {
            if stat.closed_regions.iter().all(|r| r.has_geometry()) {
                continue;
            }
            if let Some(geoms) = geom_by_layer.get(lname) {
                for (reg, (center, bounds)) in stat.closed_regions.iter_mut().zip(geoms.iter()) {
                    if !reg.has_geometry() {
                        reg.center = *center;
                        reg.bounds = *bounds;
                    }
                }
            }
        }
    }

    /// 画布默认显示范围：主体范围（裁掉离群图元），无则退回全图范围
    pub fn effective_view_bounds(&self) -> (f64, f64, f64, f64) {
        match self.view_bounds {
            Some(b) if (b.2 - b.0).abs() > 1e-9 && (b.3 - b.1).abs() > 1e-9 => b,
            _ if self.primitives.is_empty() => self
                .underlay
                .as_ref()
                .map(|u| u.bounds)
                .unwrap_or(self.bounds),
            _ => robust_view_bounds(&self.primitives, self.bounds),
        }
    }

    /// 手动设置比例（图纸单位 -> 米），来源记为 Manual。
    /// scale 必须为有限正数；label 为单位名（"mm"/"m"…，可为空串）。
    pub fn set_manual_scale(&mut self, scale: f64, label: impl Into<String>) -> Result<(), String> {
        if !scale.is_finite() || scale <= 0.0 {
            return Err(format!("比例必须为有限正数，收到 {scale}"));
        }
        self.scale = scale;
        self.unit_label = label.into();
        self.unit_source = UnitSource::Manual;
        Ok(())
    }

    /// 手动设置常用单位（mm/cm/m/inch/ft），来源记为 Manual。
    pub fn set_manual_unit(&mut self, unit: DrawingUnit) {
        self.scale = unit.scale_to_m();
        self.unit_label = unit.label().to_string();
        self.unit_source = UnitSource::Manual;
    }

    /// 待确认队列（低置信/未分类/未闭合等），等价于自由函数 uncertain_items(self)
    pub fn uncertain_items(&self) -> Vec<UncertainItem> {
        uncertain_items(self)
    }

    /// 代理/自定义对象（天正等）检测结果，来自导入诊断。
    pub fn proxy_detection(&self) -> ProxyDetection {
        let d = &self.diagnostics;
        ProxyDetection {
            proxy_entity_count: d.proxy_entity_count,
            proxy_object_count: d.proxy_object_count,
            custom_classes: d.custom_classes.clone(),
            tangent_like: d.custom_classes.iter().any(|c| c.is_tangent_like)
                || d.proxy_entity_count + d.proxy_object_count > 0,
            warning: d.proxy_warning.clone(),
            proxy_extracted_count: d.proxy_extracted_count,
            proxy_lost_types: d.proxy_lost_types.clone(),
        }
    }
}

/// 尺度合理性警告：比例/单位疑似错误时给出中文警告（含数值与校准指引），
/// 无异常返回空。判据（米制，经 `doc.scale` 换算）：
/// - 主体图纸跨度（`effective_view_bounds` 长边）>500m 或 <0.5m；
/// - 单位来源为推断且跨度异常（推断不可靠，须人工确认）；
/// - 闭合环面积（`closed_regions.area_raw × scale²`）>1000m²
///   （多半比例错误，或把图框/场地边界当房间）。
/// 校准指引统一为：两点校准（量取已知长度两点）或手动设置单位。
pub fn scale_sanity_warnings(doc: &CadDocument) -> Vec<String> {
    let mut warnings = Vec::new();
    let scale = doc.scale;
    if !scale.is_finite() || scale <= 0.0 {
        warnings.push(format!(
            "图纸比例异常（scale={scale}），面积/长度换算不可信；请用两点校准（量取已知长度两点）或手动设置单位后复核。"
        ));
        return warnings;
    }
    let b = doc.effective_view_bounds();
    let w_m = (b.2 - b.0).abs() * scale;
    let h_m = (b.3 - b.1).abs() * scale;
    let span_m = w_m.max(h_m);
    let span_abnormal = span_m > 500.0 || (span_m > 0.0 && span_m < 0.5);
    if span_m > 500.0 {
        warnings.push(format!(
            "主体图纸跨度约 {span_m:.1}m（宽 {w_m:.1}m × 高 {h_m:.1}m，当前单位 {}、比例 scale={scale}），超过常见建筑尺度 500m，疑似单位/比例错误；请用两点校准（量取已知长度两点）或手动设置单位后复核面积。",
            doc.unit_label
        ));
    } else if span_m > 0.0 && span_m < 0.5 {
        warnings.push(format!(
            "主体图纸跨度仅约 {span_m:.3}m（宽 {w_m:.3}m × 高 {h_m:.3}m，当前单位 {}、比例 scale={scale}），小于常见建筑尺度 0.5m，疑似单位/比例错误（如米制图纸按 mm 换算）；请用两点校准（量取已知长度两点）或手动设置单位后复核面积。",
            doc.unit_label
        ));
    }
    if span_abnormal && doc.unit_source == UnitSource::Inferred {
        warnings.push(format!(
            "单位来源为按图幅推断（{}）且主体跨度异常（{span_m:.3}m），推断结果不可靠；请手动设置单位，或用两点校准确认比例后再计量。",
            doc.unit_label
        ));
    }
    let mut big_count = 0usize;
    let mut big_max = 0.0f64;
    let mut big_layer = String::new();
    for stat in doc.layers.values() {
        for region in &stat.closed_regions {
            let area_m2 = region.area_raw * scale * scale;
            if area_m2.is_finite() && area_m2 > 1000.0 {
                big_count += 1;
                if area_m2 > big_max {
                    big_max = area_m2;
                    big_layer = region.layer.clone();
                }
            }
        }
    }
    if big_count > 0 {
        warnings.push(format!(
            "有 {big_count} 个闭合环面积超过 1000m²（最大 {big_max:.1}m²，图层「{big_layer}」），疑似比例错误或把图框/场地边界当房间；请用两点校准或手动设置单位复核，勿直接计入工程量。"
        ));
    }
    warnings
}

fn classify_layer_semantic(
    layer_name: &str,
    text_count: usize,
    geom_len: f64,
    block_cnt: usize,
) -> LayerSemantic {
    let up = layer_name.to_ascii_uppercase();
    let is_noise_name = [
        "NOTE",
        "TEXT",
        "TXT",
        "DIM",
        "ANNO",
        "AXIS",
        "TITLE",
        "FRAME",
        "HATCH",
        "DEFPOINTS",
    ]
    .iter()
    .any(|k| up.contains(k))
        || ["文字", "标注", "尺寸", "说明", "图框", "轴号", "辅助"]
            .iter()
            .any(|k| layer_name.contains(k))
        // beta.32：「填充墙」是砌体墙可计量，不得因「填充」被
        // 标不可计量而排除几何识别；纯填充（类别非墙）仍噪声。
        || (layer_name.contains("填充")
            && !classify_layer_category(layer_name).is_wall());
    if is_noise_name || (text_count > 0 && geom_len < 1e-4 && block_cnt == 0) {
        LayerSemantic::NonQuantifiable
    } else {
        LayerSemantic::Quantifiable
    }
}

fn compute_file_sha256(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            format!("{:x}", hasher.finalize())[..16].to_string()
        }
        Err(_) => "unknown".into(),
    }
}

// ---------- v1.2.0: DWG 转换器发现（环境变量 / 注册表 / 多盘扫描）+ 真实失败日志 ----------

fn env_exe(var: &str, exe_names: &[&str], log: &mut Vec<String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(v) = std::env::var(var) {
        let v = v.trim().trim_matches('"').to_string();
        if !v.is_empty() {
            let p = PathBuf::from(&v);
            if p.is_file() {
                log.push(format!("[环境变量 {var}] 指定文件: {}", p.display()));
                out.push(p);
            } else if p.is_dir() {
                for name in exe_names {
                    let cand = p.join(name);
                    if cand.is_file() {
                        log.push(format!("[环境变量 {var}] 目录中找到: {}", cand.display()));
                        out.push(cand);
                    }
                }
                if out.is_empty() {
                    log.push(format!(
                        "[环境变量 {var}] 目录 {} 下未找到 {:?}",
                        p.display(),
                        exe_names
                    ));
                }
            } else {
                log.push(format!("[环境变量 {var}] 路径不存在: {v}"));
            }
        }
    }
    out
}

/// 从一段文本（注册表输出等）里提取形似 Windows 路径、且以目标 exe 结尾的片段
fn extract_exe_paths(text: &str, exe_names: &[&str]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let lower = text.to_ascii_lowercase();
    for name in exe_names {
        let needle = name.to_ascii_lowercase();
        let mut start = 0usize;
        while let Some(pos) = lower[start..].find(&needle) {
            let match_start = start + pos;
            let end = match_start + needle.len();
            // 向前回溯到最近的引号/换行边界（按 char 边界，避免切碎中文）
            let mut begin = 0usize;
            for (i, c) in text[..match_start].char_indices() {
                if c == '"' || c == '\'' || c == '\n' || c == '\r' || c == '\t' {
                    begin = i + c.len_utf8();
                }
            }
            // 若片段里有盘符 X:\，从盘符处开始（去掉注册表键名等前缀）
            let seg = &text[begin..end];
            let seg_bytes = seg.as_bytes();
            let mut drive_at: Option<usize> = None;
            if seg_bytes.len() > 2 {
                for i in 0..seg_bytes.len() - 2 {
                    if seg_bytes[i].is_ascii_alphabetic()
                        && seg_bytes[i + 1] == b':'
                        && seg_bytes[i + 2] == b'\\'
                    {
                        drive_at = Some(i);
                    }
                }
            }
            let cand = match drive_at {
                Some(i) => seg[i..].trim().trim_matches('"').trim().to_string(),
                None => seg.trim().trim_matches('"').trim().to_string(),
            };
            if cand.len() > name.len() {
                let p = PathBuf::from(&cand);
                if !out.contains(&p) {
                    out.push(p);
                }
            }
            start = end;
        }
    }
    out
}

fn reg_query(key: &str, log: &mut Vec<String>) -> String {
    match Command::new("reg").args(["query", key, "/s"]).output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            // 注册表键不存在是正常情况（未装对应软件），不逐条记日志，避免刷屏
            let _ = stderr;
            stdout
        }
        Err(e) => {
            log.push(format!("[注册表] 无法执行 reg query {key}: {e}"));
            String::new()
        }
    }
}

/// 注册表搜索 AutoCAD / 天正(Tangent) / ODA 安装路径
fn registry_exe_candidates(exe_names: &[&str], log: &mut Vec<String>) -> Vec<PathBuf> {
    let keys = [
        r"HKLM\SOFTWARE\Autodesk\AutoCAD",
        r"HKCU\SOFTWARE\Autodesk\AutoCAD",
        r"HKLM\SOFTWARE\WOW6432Node\Autodesk\AutoCAD",
        r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\acad.exe",
        r"HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\acad.exe",
        r"HKLM\SOFTWARE\Tangent",
        r"HKCU\SOFTWARE\Tangent",
        r"HKLM\SOFTWARE\WOW6432Node\Tangent",
        r"HKLM\SOFTWARE\天正",
        r"HKCU\SOFTWARE\天正",
        r"HKLM\SOFTWARE\ODA",
        r"HKLM\SOFTWARE\Open Design Alliance",
    ];
    let mut out: Vec<PathBuf> = Vec::new();
    for key in keys {
        let text = reg_query(key, log);
        if text.is_empty() {
            continue;
        }
        // 1) 直接出现 exe 全路径
        for p in extract_exe_paths(&text, exe_names) {
            if p.is_file() && !out.contains(&p) {
                log.push(format!("[注册表] {key} -> {}", p.display()));
                out.push(p);
            }
        }
        // 2) 安装目录类键值（InstallLocation / AcadLocation / Location 等）：拼 exe 名
        for line in text.lines() {
            let low = line.to_ascii_lowercase();
            if low.contains("installlocation")
                || low.contains("acadlocation")
                || low.contains("installpath")
                || low.contains("location")
            {
                if let Some(idx) = line.find("REG_SZ") {
                    let dir = line[idx + 6..].trim().trim_matches('"');
                    if dir.len() > 3 {
                        for name in exe_names {
                            let cand = Path::new(dir).join(name);
                            if cand.is_file() && !out.contains(&cand) {
                                log.push(format!("[注册表] {key} 安装目录 -> {}", cand.display()));
                                out.push(cand);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn scan_dir_for_exes(dir: &Path, exe_names: &[&str], depth: usize, out: &mut Vec<PathBuf>) {
    if depth == 0 || out.len() >= 24 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan_dir_for_exes(&path, exe_names, depth - 1, out);
        } else if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
            if exe_names.iter().any(|n| n.eq_ignore_ascii_case(fname)) && !out.contains(&path) {
                out.push(path);
            }
        }
        if out.len() >= 24 {
            return;
        }
    }
}

/// 扫描 C/D/E 盘常见安装目录
fn disk_scan_candidates(exe_names: &[&str], log: &mut Vec<String>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let roots = [
        "Program Files\\Autodesk",
        "Program Files (x86)\\Autodesk",
        "Autodesk",
        "Program Files\\ODA",
        "Program Files (x86)\\ODA",
        "ODA",
        "Program Files\\Tangent",
        "Program Files (x86)\\Tangent",
        "Tangent",
        "天正",
        "Program Files\\天正",
    ];
    for drive in ["C", "D", "E"] {
        for root in roots {
            let dir = PathBuf::from(format!("{drive}:\\{root}"));
            if dir.is_dir() {
                let before = out.len();
                scan_dir_for_exes(&dir, exe_names, 3, &mut out);
                if out.len() > before {
                    log.push(format!(
                        "[磁盘扫描] {} 找到 {} 个候选",
                        dir.display(),
                        out.len() - before
                    ));
                }
            }
        }
    }
    out
}

fn dedup_existing(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if p.is_file() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn find_oda_candidates(log: &mut Vec<String>) -> Vec<PathBuf> {
    let names = ["ODAFileConverter.exe"];
    let mut all = env_exe("GCSP_ODA_PATH", &names, log);
    all.extend(registry_exe_candidates(&names, log));
    all.extend(disk_scan_candidates(&names, log));
    dedup_existing(all)
}

fn find_autocad_candidates(log: &mut Vec<String>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    // 返回 (accoreconsole 候选, acad.exe 候选)
    let mut core = env_exe("GCSP_ACAD_PATH", &["accoreconsole.exe"], log);
    let mut acad = env_exe("GCSP_ACAD_PATH", &["acad.exe"], log);
    core.extend(registry_exe_candidates(&["accoreconsole.exe"], log));
    acad.extend(registry_exe_candidates(&["acad.exe"], log));
    core.extend(disk_scan_candidates(&["accoreconsole.exe"], log));
    acad.extend(disk_scan_candidates(&["acad.exe"], log));
    // acad.exe 同目录通常有 accoreconsole.exe，反之亦然
    for a in acad.clone() {
        if let Some(dir) = a.parent() {
            core.push(dir.join("accoreconsole.exe"));
        }
    }
    for c in core.clone() {
        if let Some(dir) = c.parent() {
            acad.push(dir.join("acad.exe"));
        }
    }
    (dedup_existing(core), dedup_existing(acad))
}

fn brief_output(out: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let mut parts = vec![format!("退出码 {}", out.status)];
    if !stdout.is_empty() {
        parts.push(format!(
            "stdout: {}",
            stdout.chars().take(400).collect::<String>()
        ));
    }
    if !stderr.is_empty() {
        parts.push(format!(
            "stderr: {}",
            stderr.chars().take(400).collect::<String>()
        ));
    }
    parts.join(" | ")
}

/// 代理提取旁路文件路径：`<dxf 文件名>.proxy.json`，与临时 DXF 同目录。
fn proxy_sidecar_path(dxf_path: &Path) -> PathBuf {
    let mut name = dxf_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".proxy.json");
    dxf_path.with_file_name(name)
}

/// 遍历 acadrust 文档中的自定义实体（天正等 Extended/Unknown），把其
/// `common.graphic_data` 代理图形解码为标准 LWPOLYLINE/TEXT 注入文档
/// （图层名加「-代理提取」后缀），随后写 DXF 时即成为可计量几何。
/// 无 graphic_data 时 Arch 实体退回其已解码的 profiles 轮廓。
/// 标准实体即使带 graphic_data 也不提取（已有标准几何，避免双份）。
/// 返回提取统计与仍丢失的构件类型，供旁路文件传给 load 流程。
fn extract_and_inject_proxy_graphics(
    doc: &mut acadrust::CadDocument,
) -> proxy::ProxyExtractionSidecar {
    use acadrust::entities::{
        EntityType as AcadEntityType, ExtendedEntityData, LwPolyline, Text as AcadText,
    };
    use acadrust::types::{Vector2, Vector3};
    use proxy::ExtractedProxyGraphic;

    // (提取图形, 源实体 owner)：注入时保持同一 owner，块内代理实体提取的
    // 图形回到同一块定义，DXF 展开时按每个实例变换（beta.15）；若一律
    // 注入模型空间，块内坐标会错位且多实例只计一份。
    let mut extracted: Vec<(ExtractedProxyGraphic, acadrust::Handle)> = Vec::new();
    let mut lost_names: Vec<String> = Vec::new();
    let mut extracted_entities = 0usize;
    let mut lost_entities = 0usize;
    for entity in doc.entities() {
        let (class_name, arch_profiles): (String, Option<Vec<Vec<Vector3>>>) = match entity {
            AcadEntityType::Extended(e) => match &e.data {
                ExtendedEntityData::Proxy(p) => (
                    if p.dxf_subclass.trim().is_empty() {
                        "ACAD_PROXY_ENTITY".to_string()
                    } else {
                        p.dxf_subclass.clone()
                    },
                    None,
                ),
                ExtendedEntityData::RegisteredClass(d) => (d.dxf_name.clone(), None),
                ExtendedEntityData::Arch(d) => (d.dxf_name.clone(), Some(d.profiles.clone())),
                _ => continue, // 标准扩展实体（相机/剖面等），非天正构件
            },
            AcadEntityType::Unknown(u) => (u.dxf_name.clone(), None),
            _ => continue,
        };
        let layer = {
            let l = entity.common().layer.trim();
            if l.is_empty() {
                "0".to_string()
            } else {
                l.to_string()
            }
        };
        let mut items = match &entity.common().graphic_data {
            Some(data) if !data.is_empty() => proxy::decode_proxy_graphics(data, &layer),
            _ => Vec::new(),
        };
        if items.is_empty() {
            if let Some(profiles) = arch_profiles {
                for profile in profiles {
                    let pts: Vec<(f64, f64)> = profile
                        .iter()
                        .filter(|pt| pt.x.is_finite() && pt.y.is_finite())
                        .map(|pt| (pt.x, pt.y))
                        .collect();
                    if pts.len() >= 2 {
                        let closed = pts.len() >= 4
                            && (pts.first().unwrap().0 - pts.last().unwrap().0).abs() <= 1e-9
                            && (pts.first().unwrap().1 - pts.last().unwrap().1).abs() <= 1e-9;
                        let pts = if closed {
                            pts[..pts.len() - 1].to_vec()
                        } else {
                            pts
                        };
                        items.push(ExtractedProxyGraphic::Polyline {
                            layer: format!("{layer}{}", proxy::PROXY_EXTRACTED_LAYER_SUFFIX),
                            pts,
                            closed,
                        });
                    }
                }
            }
        }
        if items.is_empty() {
            lost_entities += 1;
            lost_names.push(class_name);
        } else {
            extracted_entities += 1;
            let owner = entity.common().owner_handle;
            extracted.extend(items.into_iter().map(|item| (item, owner)));
        }
    }

    let mut injected = 0usize;
    for (item, owner) in extracted {
        let ok = match item {
            ExtractedProxyGraphic::Polyline { layer, pts, closed } => {
                let mut pl =
                    LwPolyline::from_points(pts.iter().map(|&(x, y)| Vector2::new(x, y)).collect());
                pl.is_closed = closed;
                pl.common.layer = layer;
                pl.common.owner_handle = owner;
                doc.add_entity(AcadEntityType::LwPolyline(pl)).is_ok()
            }
            ExtractedProxyGraphic::Text {
                layer,
                text,
                x,
                y,
                height,
            } => {
                let mut t = AcadText::with_value(text, Vector3::new(x, y, 0.0)).with_height(height);
                t.common.layer = layer;
                t.common.owner_handle = owner;
                doc.add_entity(AcadEntityType::Text(t)).is_ok()
            }
        };
        if ok {
            injected += 1;
        }
    }
    proxy::ProxyExtractionSidecar {
        extracted_count: injected,
        extracted_entities,
        lost_entities,
        lost_types: proxy::lost_type_labels(lost_names.iter().map(|n| n.as_str())),
    }
}

/// 内置纯 Rust DWG 转换（acadrust）：无需 AutoCAD/ODA，DWG R12-R2018+ -> DXF。
/// 天正等自定义实体先做代理图形提取：解码 graphic_data 为标准
/// LWPOLYLINE/TEXT 注入后再写 DXF（图层带「-代理提取」后缀），
/// 提取统计经旁路文件 `<dxf>.proxy.json` 传给 load 流程合并诊断，
/// 避免 load 再从 DXF 代理实体重复提取导致双份计量。
fn convert_dwg_builtin(dwg_path: &Path, out_dxf: &Path, log: &mut Vec<String>) -> bool {
    let dwg_owned = dwg_path.to_path_buf();
    let out_owned = out_dxf.to_path_buf();
    // 解析器面对损坏/非标文件可能 panic，捕获后回退外部路径，不拖垮应用
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        move || -> Result<(usize, proxy::ProxyExtractionSidecar), String> {
            let mut reader =
                acadrust::DwgReader::from_file(&dwg_owned).map_err(|e| e.to_string())?;
            let mut doc = reader.read().map_err(|e| e.to_string())?;
            let sidecar = extract_and_inject_proxy_graphics(&mut doc);
            let n = doc.entities().count();
            acadrust::DxfWriter::new(&doc)
                .write_to_file(&out_owned)
                .map_err(|e| e.to_string())?;
            if sidecar.extracted_count > 0 || sidecar.lost_entities > 0 {
                if let Ok(json) = serde_json::to_string(&sidecar) {
                    let _ = std::fs::write(proxy_sidecar_path(&out_owned), json);
                }
            }
            Ok((n, sidecar))
        },
    ));
    match result {
        Ok(Ok((n, sidecar))) if out_dxf.exists() => {
            log.push(format!(
                "[内置 acadrust] DWG 解析成功，实体 {n} 个，已写出 DXF；代理图形提取 {} 个（{} 个自定义实体成功、{} 个仍丢失{}）",
                sidecar.extracted_count,
                sidecar.extracted_entities,
                sidecar.lost_entities,
                if sidecar.lost_types.is_empty() {
                    String::new()
                } else {
                    format!("：{}", sidecar.lost_types.join("、"))
                }
            ));
            true
        }
        Ok(Ok(_)) => {
            log.push("[内置 acadrust] 未写出 DXF 文件".into());
            false
        }
        Ok(Err(e)) => {
            log.push(format!("[内置 acadrust] 转换失败: {e}"));
            false
        }
        Err(_) => {
            log.push("[内置 acadrust] 解析异常(panic)，已回退外部转换".into());
            false
        }
    }
}

pub fn convert_dwg_to_temp_dxf(dwg_path: &Path) -> Result<(PathBuf, String), String> {
    let temp_dir = std::env::temp_dir().join("squirrel_qty_cad");
    std::fs::create_dir_all(&temp_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    let stem = dwg_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("drawing");
    let out_dxf = temp_dir.join(format!("{stem}_converted.dxf"));
    let _ = std::fs::remove_file(&out_dxf);
    // 清掉上次的代理提取旁路文件，防止外部转换成功时误读旧统计
    let _ = std::fs::remove_file(proxy_sidecar_path(&out_dxf));
    let mut log: Vec<String> = Vec::new();

    // 0) 内置纯 Rust 转换（无 AutoCAD 也能导入 DWG）
    if convert_dwg_builtin(dwg_path, &out_dxf, &mut log) {
        return Ok((out_dxf, "通过内置引擎转换 DWG 成功（无需 AutoCAD）".into()));
    }

    // 1) ODA File Converter
    let oda_cands = find_oda_candidates(&mut log);
    if oda_cands.is_empty() {
        log.push("[ODA] 未找到 ODAFileConverter.exe（可设置环境变量 GCSP_ODA_PATH 指向其 exe 或所在目录）".into());
    }
    for oda_exe in &oda_cands {
        let in_dir = temp_dir.join("oda_in");
        let _ = std::fs::remove_dir_all(&in_dir);
        if let Err(e) = std::fs::create_dir_all(&in_dir) {
            log.push(format!("[ODA] 创建临时输入目录失败: {e}"));
            continue;
        }
        let copy_dwg = in_dir.join(dwg_path.file_name().unwrap_or_default());
        if let Err(e) = std::fs::copy(dwg_path, &copy_dwg) {
            log.push(format!("[ODA] 复制 DWG 到临时目录失败: {e}"));
            continue;
        }
        match Command::new(oda_exe)
            .arg(&in_dir)
            .arg(&temp_dir)
            .arg("ACAD2018")
            .arg("DXF")
            .arg("0")
            .arg("1")
            .output()
        {
            Ok(out) => {
                let oda_out = temp_dir.join(format!("{stem}.dxf"));
                log.push(format!(
                    "[ODA] {} -> {}",
                    oda_exe.display(),
                    brief_output(&out)
                ));
                if oda_out.exists() {
                    let _ = std::fs::rename(&oda_out, &out_dxf);
                    if out_dxf.exists() {
                        return Ok((
                            out_dxf,
                            format!("通过 ODA 转换 DWG 成功（{}）", oda_exe.display()),
                        ));
                    }
                }
            }
            Err(e) => log.push(format!("[ODA] 启动 {} 失败: {e}", oda_exe.display())),
        }
    }

    // 2) AutoCAD Core Console (accoreconsole.exe)
    let (core_cands, acad_cands) = find_autocad_candidates(&mut log);
    if core_cands.is_empty() && acad_cands.is_empty() {
        log.push("[AutoCAD] 未找到 acad.exe / accoreconsole.exe（可设置环境变量 GCSP_ACAD_PATH 指向 acad.exe 或其所在目录）".into());
    }
    let scr_path = temp_dir.join("export_dxf.scr");
    let scr_content = format!("._SAVEAS\nDXF\n16\n\"{}\"\n._QUIT\n_Y\n", out_dxf.display());
    match std::fs::write(&scr_path, &scr_content) {
        Ok(()) => {
            for console_exe in &core_cands {
                match Command::new(console_exe)
                    .args([
                        "/i",
                        &dwg_path.to_string_lossy(),
                        "/s",
                        &scr_path.to_string_lossy(),
                        "/l",
                        "zh-CN",
                    ])
                    .output()
                {
                    Ok(out) => {
                        log.push(format!(
                            "[accoreconsole] {} -> {}",
                            console_exe.display(),
                            brief_output(&out)
                        ));
                        if out_dxf.exists() {
                            return Ok((
                                out_dxf,
                                format!(
                                    "通过 AutoCAD Core Console 转换 DWG 成功（{}）",
                                    console_exe.display()
                                ),
                            ));
                        }
                    }
                    Err(e) => log.push(format!(
                        "[accoreconsole] 启动 {} 失败: {e}",
                        console_exe.display()
                    )),
                }
            }
            // 3) acad.exe 批处理脚本模式
            for acad_exe in &acad_cands {
                match Command::new(acad_exe)
                    .args([
                        &dwg_path.to_string_lossy().to_string(),
                        "/b",
                        &scr_path.to_string_lossy().to_string(),
                    ])
                    .output()
                {
                    Ok(out) => {
                        log.push(format!(
                            "[acad /b] {} -> {}",
                            acad_exe.display(),
                            brief_output(&out)
                        ));
                        if out_dxf.exists() {
                            return Ok((
                                out_dxf,
                                format!(
                                    "通过 AutoCAD 批处理转换 DWG 成功（{}）",
                                    acad_exe.display()
                                ),
                            ));
                        }
                    }
                    Err(e) => log.push(format!("[acad /b] 启动 {} 失败: {e}", acad_exe.display())),
                }
            }
        }
        Err(e) => log.push(format!(
            "[AutoCAD] 写脚本文件 {} 失败: {e}",
            scr_path.display()
        )),
    }

    // 4) 本机 AutoCAD COM（PowerShell）
    let dwg_esc = dwg_path.to_string_lossy().replace('\'', "''");
    let dxf_esc = out_dxf.to_string_lossy().replace('\'', "''");
    let ps_script = format!(
        r#"$ErrorActionPreference = 'Stop'
$acad = $null
try {{ $acad = [Runtime.InteropServices.Marshal]::GetActiveObject('AutoCAD.Application') }} catch {{}}
if (-not $acad) {{ $acad = New-Object -ComObject AutoCAD.Application }}
$doc = $acad.Documents.Open('{dwg_esc}', $true)
$doc.SaveAs('{dxf_esc}', 61)
$doc.Close($false)
"#
    );
    match Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script])
        .output()
    {
        Ok(out) => {
            log.push(format!(
                "[AutoCAD COM] powershell -> {}",
                brief_output(&out)
            ));
            if out.status.success() && out_dxf.exists() {
                return Ok((out_dxf, "通过本机 AutoCAD COM 转换 DWG 成功".into()));
            }
        }
        Err(e) => log.push(format!("[AutoCAD COM] 启动 powershell 失败: {e}")),
    }

    // 详细日志写文件，界面只显示简短结论，避免状态栏被日志刷屏
    let log_path = temp_dir.join("dwg_convert.log");
    let _ = std::fs::write(&log_path, log.join("\n"));
    let found_any = !oda_cands.is_empty() || !core_cands.is_empty() || !acad_cands.is_empty();
    let reason = if found_any {
        "找到了转换程序但转换未成功"
    } else {
        "内置引擎未能解析此 DWG，且本机未检测到 AutoCAD / 天正 / ODA 转换程序"
    };
    Err(format!(
        "未能自动转换此 .dwg：{reason}。处理办法：① 在天正/AutoCAD 中打开该图纸，输入 LCZH 导出 T3/DXF(.dxf) 后再导入；② 或设置环境变量 GCSP_ACAD_PATH 指向 acad.exe、GCSP_ODA_PATH 指向 ODAFileConverter.exe 后重试。详细日志：{}",
        log_path.display()
    ))
}

/// 与 `load_cad_file` 相同，但错误为可区分类型：扫描 PDF 提取底图失败时
/// 返回 `PdfImportError::ScannedPdf{pages, image_count}`（提取成功则直接
/// 返回带 `underlay` 底图的 CadDocument）；PNG/JPG 图片图纸同样返回带
/// 底图的文档。手动校准入口见两点校准 `calibrate_two_point` + 手动量测；
/// 其余失败为 `PdfImportError::Other(中文消息)`，可直接展示。
pub fn load_cad_file_typed(path: &Path) -> Result<CadDocument, PdfImportError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "pdf" {
        let display_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("drawing")
            .to_string();
        let sha = compute_file_sha256(path);
        return pdf::load_pdf_document(path, &display_name, &sha);
    }
    load_cad_file(path).map_err(PdfImportError::Other)
}

/// DXF 文本编码探测（beta.29 A7）：内容是合法 UTF-8（含纯 ASCII、
/// 带 BOM）按 UTF-8 解，否则按 GBK 解——国内 AutoCAD/天正导出的
/// DXF 多为 GBK（ANSI 代码页 936），dxf crate 默认 WINDOWS_1252
/// 会把中文图层名/文字解成乱码，图层分类与房名全失效。二进制
/// DXF 字节通常非合法 UTF-8 落 GBK，其字符串段本就是 ANSI/GBK，
/// 同样适用。
fn detect_dxf_encoding(bytes: &[u8]) -> &'static encoding_rs::Encoding {
    if std::str::from_utf8(bytes).is_ok() {
        encoding_rs::UTF_8
    } else {
        encoding_rs::GBK
    }
}

pub fn load_cad_file(path: &Path) -> Result<CadDocument, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let display_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("drawing")
        .to_string();
    let sha = compute_file_sha256(path);

    if ext == "pdf" {
        // 矢量 PDF：解析内容流路径转几何；扫描件（仅图片）提取最大图片
        // 作底图返回，提取失败才报错（文本与 PdfImportError::ScannedPdf
        // 的 Display 一致，可区分类型见 load_cad_file_typed）
        return pdf::load_pdf_document(path, &display_name, &sha).map_err(|e| e.to_string());
    }
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
        // 图片图纸：内嵌为底图（像素坐标系），两点校准后描量测，文字走 OCR 通道
        return underlay::load_image_document(path, &display_name, &sha);
    }
    let (dxf_path, note) = if ext == "dwg" {
        convert_dwg_to_temp_dxf(path)?
    } else if ext == "dxf" {
        (path.to_path_buf(), "标准 DXF 图纸".into())
    } else {
        return Err(
            "仅支持导入 .dwg、.dxf、.pdf（矢量/扫描 PDF）或 .png/.jpg/.jpeg（图片底图）格式图纸"
                .into(),
        );
    };

    // A7 编码探测：先读字节判 UTF-8/GBK 再按编码解析（见
    // detect_dxf_encoding）；读不到字节时退回 UTF-8 让 load 报错
    let dxf_bytes = std::fs::read(&dxf_path).unwrap_or_default();
    let dxf_encoding = detect_dxf_encoding(&dxf_bytes);
    let drawing = Drawing::load_file_with_encoding(&dxf_path, dxf_encoding)
        .map_err(|e| format!("DXF 解析失败（建议在 AutoCAD 中另存为 2013/2018 DXF）: {e}"))?;

    // DWG 内置转换已把代理图形提取为标准实体注入 DXF，并写旁路统计；
    // 有旁路文件时不再从 DXF 代理实体重复提取（防双份计量）。
    // 直接导入 DXF（或外部转换）无旁路文件，走下方 310 组码解码。
    let proxy_sidecar: Option<proxy::ProxyExtractionSidecar> = if ext == "dwg" {
        std::fs::read_to_string(proxy_sidecar_path(&dxf_path))
            .ok()
            .and_then(|json| serde_json::from_str(&json).ok())
    } else {
        None
    };
    // DXF 文本只解码一次：图层冻结 flags 扫描（dxf crate 丢弃 70 组码）
    // 与代理标记兜底计数共用，按 A7 探测编码解码（GBK 图纸旧版
    // read_to_string 直接失败、冻结/代理扫描全降级）。二进制 DXF
    // （AutoCAD Binary DXF 哨兵头）无文本可扫，冻结过滤降级
    // （关闭图层仍由 drawing.layers() 的 is_layer_on 判断）。
    let dxf_text = if dxf_bytes.starts_with(b"AutoCAD Binary DXF") {
        None
    } else {
        Some(dxf_encoding.decode(&dxf_bytes).0.into_owned())
    };

    // 统一实体发射：顶层实体 + INSERT 递归展开（beta.15），含图纸
    // 空间/冻结/关闭图层过滤、bulge 弧段、0 层与 ByBlock 继承。
    // DWG 经 acadrust 转 DXF 后走同一路径（转换不炸开图块，无双重展开）。
    let mut builder =
        block_expand::DxfImportBuilder::new(&drawing, dxf_text.as_deref(), proxy_sidecar.is_some());
    let raw_count = builder.emit_top_level(&drawing);
    let block_expand::DxfImportBuilder {
        primitives,
        block_instances,
        text_items,
        mut layers,
        mut diag,
        bounds: (mut min_x, mut min_y, mut max_x, mut max_y),
        proxy_extracted_entities,
        proxy_lost_entities,
        proxy_extracted_item_count: dxf_proxy_extracted_count,
        ..
    } = builder;

    for stat in layers.values_mut() {
        let blk_sum: usize = stat.block_counts.values().sum();
        stat.semantic = classify_layer_semantic(
            &stat.layer_name,
            stat.text_count,
            stat.total_length_raw,
            blk_sum,
        );
        if stat.semantic == LayerSemantic::NonQuantifiable {
            diag.ignored_layer_count += 1;
        }
    }

    if !min_x.is_finite() || !max_x.is_finite() || (max_x - min_x).abs() < 1e-6 {
        min_x = 0.0;
        min_y = 0.0;
        max_x = 1000.0;
        max_y = 1000.0;
    }

    let full_bounds = (min_x, min_y, max_x, max_y);
    let view_bounds = robust_view_bounds(&primitives, full_bounds);
    // 单位检测：优先 DXF header $INSUNITS（文本扫描，dxf crate 不暴露），
    // 无声明/无单位时按主体图幅推断。DWG 内置转换出的临时 DXF 同样走此路。
    let insunits_code = read_insunits_code(&dxf_path);
    let (scale, unit_label, unit_source) = detect_unit(insunits_code, view_bounds);
    let unit_note = match unit_source {
        UnitSource::Insunits => format!("单位 {unit_label}（$INSUNITS）"),
        _ => format!("单位 {unit_label}（按图幅推断，请确认）"),
    };
    // 天正/代理对象检测：解析计数 + CLASSES 自定义类；解析器若丢弃代理实体，
    // 用 DXF 文本扫描兜底（取较大值，避免漏报）。
    let mut proxy = detect_proxy_objects(&drawing);
    if let Some(text) = &dxf_text {
        let (text_entity, text_object) = scan_dxf_text_for_proxy(text);
        proxy.proxy_entity_count = proxy.proxy_entity_count.max(text_entity);
        proxy.proxy_object_count = proxy.proxy_object_count.max(text_object);
        proxy.tangent_like = proxy.tangent_like || proxy.has_proxy();
    }
    // 合并代理图形提取结果：DWG 内置转换走旁路统计（注入的实体已在
    // primitives 中），DXF 直接导入走 310 解码统计。仍丢失类型：
    // 旁路文件直接给出；DXF 侧无法按类对应代理实体，有未提取的代理
    // 实体/对象（或完全未提取而有带实例自定义类）时，带实例的自定义
    // 类全部记为丢失（中文映射），无类登记时记「代理对象」。
    if let Some(sidecar) = &proxy_sidecar {
        proxy.proxy_extracted_count = sidecar.extracted_count;
        proxy.proxy_lost_types = sidecar.lost_types.clone();
    } else {
        proxy.proxy_extracted_count = dxf_proxy_extracted_count;
        let unextracted = proxy_lost_entities.max(
            proxy
                .proxy_entity_count
                .saturating_sub(proxy_extracted_entities),
        );
        let has_loss = unextracted > 0
            || proxy.proxy_object_count > 0
            || (proxy.proxy_extracted_count == 0
                && proxy.custom_classes.iter().any(|c| c.instance_count > 0));
        proxy.proxy_lost_types = if has_loss {
            let labels = proxy::lost_type_labels(
                proxy
                    .custom_classes
                    .iter()
                    .filter(|c| c.instance_count > 0)
                    .map(|c| c.record_name.as_str()),
            );
            if labels.is_empty() && proxy.has_proxy() {
                vec!["代理对象".to_string()]
            } else {
                labels
            }
        } else {
            Vec::new()
        };
    }
    proxy.warning = proxy_warning_text_with_extraction(
        proxy.proxy_entity_count,
        proxy.proxy_object_count,
        &proxy.custom_classes,
        proxy.proxy_extracted_count,
        &proxy.proxy_lost_types,
    );
    diag.proxy_entity_count = proxy.proxy_entity_count;
    diag.proxy_object_count = proxy.proxy_object_count;
    diag.custom_classes = proxy.custom_classes.clone();
    diag.proxy_warning = proxy.warning.clone();
    diag.proxy_extracted_count = proxy.proxy_extracted_count;
    diag.proxy_lost_types = proxy.proxy_lost_types.clone();

    // 图块展开/过滤摘要（beta.15）：有展开或跳过时附在备注里，
    // 详细计数见 diagnostics 的 expanded_*/skipped_* 字段。
    let mut expand_note = String::new();
    if diag.expanded_block_primitive_count > 0 || diag.expanded_block_text_count > 0 {
        expand_note.push_str(&format!(
            "；已展开图块 {} 个实例（图元 {} 条、文字 {} 条）",
            block_instances.len(),
            diag.expanded_block_primitive_count,
            diag.expanded_block_text_count
        ));
    }
    let skipped_total = diag.skipped_paper_space_count
        + diag.skipped_frozen_layer_count
        + diag.skipped_off_layer_count
        + diag.skipped_invisible_entity_count;
    if skipped_total > 0 {
        expand_note.push_str(&format!(
            "；已跳过图纸空间 {}、冻结图层 {}、关闭图层 {}、不可见 {} 个实体",
            diag.skipped_paper_space_count,
            diag.skipped_frozen_layer_count,
            diag.skipped_off_layer_count,
            diag.skipped_invisible_entity_count
        ));
    }
    if diag.unresolved_block_count > 0
        || diag.skipped_block_depth_count > 0
        || diag.skipped_block_expansion_limit_count > 0
    {
        expand_note.push_str(&format!(
            "；未展开图块实例：无定义 {}、超深度 {}、超预算 {}",
            diag.unresolved_block_count,
            diag.skipped_block_depth_count,
            diag.skipped_block_expansion_limit_count
        ));
    }
    let final_note = if let Some(warning) = &proxy.warning {
        format!("{note}；{unit_note}{expand_note}（警告：{warning}）")
    } else if primitives.is_empty() && raw_count > 0 {
        format!(
            "{note}；{unit_note}{expand_note}（提示：未识别出标准几何线，若含天正代理实体，请在天正执行 LCZH 转 T3 后导入）"
        )
    } else {
        format!("{note}；{unit_note}{expand_note}")
    };

    Ok(CadDocument {
        display_name,
        source_sha256: sha,
        primitives,
        layers,
        bounds: full_bounds,
        view_bounds: Some(view_bounds),
        raw_entity_count: raw_count,
        diagnostics: diag,
        note: final_note,
        scale,
        unit_source,
        unit_label,
        insunits_code,
        block_instances,
        text_items,
        underlay: None,
    })
}

/// 内置示例图纸（无需找 DXF，一键体验 导入 -> 取量 -> 持久化 -> 反向定位高亮 闭环！）
pub fn build_demo_drawing() -> CadDocument {
    let mut layers = BTreeMap::new();
    let primitives = vec![
        CadPrimitive::Polyline {
            layer: "ROOM".into(),
            pts: vec![(0.0, 0.0), (5400.0, 0.0), (5400.0, 4200.0), (0.0, 4200.0)],
            closed: true,
            color_idx: 4,
            block_instance: None,
        },
        CadPrimitive::Polyline {
            layer: "ROOM".into(),
            pts: vec![
                (5400.0, 0.0),
                (9000.0, 0.0),
                (9000.0, 4200.0),
                (5400.0, 4200.0),
            ],
            closed: true,
            color_idx: 4,
            block_instance: None,
        },
        CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 0.0,
            y1: 0.0,
            x2: 9000.0,
            y2: 0.0,
            color_idx: 7,
            block_instance: None,
        },
        CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 0.0,
            y1: 4200.0,
            x2: 9000.0,
            y2: 4200.0,
            color_idx: 7,
            block_instance: None,
        },
        CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 0.0,
            y1: 0.0,
            x2: 0.0,
            y2: 4200.0,
            color_idx: 7,
            block_instance: None,
        },
        CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 5400.0,
            y1: 0.0,
            x2: 5400.0,
            y2: 4200.0,
            color_idx: 7,
            block_instance: None,
        },
        CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 9000.0,
            y1: 0.0,
            x2: 9000.0,
            y2: 4200.0,
            color_idx: 7,
            block_instance: None,
        },
        CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 1200.0,
            cy: 1200.0,
            r: 250.0,
            color_idx: 1,
            block_instance: None,
        },
        CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 7800.0,
            cy: 3000.0,
            r: 250.0,
            color_idx: 1,
            block_instance: None,
        },
    ];
    layers.insert(
        "ROOM".into(),
        LayerStat {
            layer_name: "ROOM".into(),
            entity_count: 2,
            text_count: 0,
            total_length_raw: 34800.0,
            closed_regions: vec![
                ClosedRegionItem::new(
                    "ROOM".into(),
                    5400.0 * 4200.0,
                    19200.0,
                    (2700.0, 2100.0),
                    (0.0, 0.0, 5400.0, 4200.0),
                ),
                ClosedRegionItem::new(
                    "ROOM".into(),
                    3600.0 * 4200.0,
                    15600.0,
                    (7200.0, 2100.0),
                    (5400.0, 0.0, 9000.0, 4200.0),
                ),
            ],
            block_counts: BTreeMap::new(),
            visible: true,
            semantic: LayerSemantic::Quantifiable,
        },
    );
    layers.insert(
        "WALL".into(),
        LayerStat {
            layer_name: "WALL".into(),
            entity_count: 5,
            text_count: 0,
            total_length_raw: 30600.0,
            closed_regions: Vec::new(),
            block_counts: BTreeMap::new(),
            visible: true,
            semantic: LayerSemantic::Quantifiable,
        },
    );
    layers.insert(
        "COLUMN".into(),
        LayerStat {
            layer_name: "COLUMN".into(),
            entity_count: 2,
            text_count: 0,
            total_length_raw: 3141.6,
            closed_regions: vec![
                ClosedRegionItem::new(
                    "COLUMN".into(),
                    196349.5,
                    1570.8,
                    (1200.0, 1200.0),
                    (950.0, 950.0, 1450.0, 1450.0),
                ),
                ClosedRegionItem::new(
                    "COLUMN".into(),
                    196349.5,
                    1570.8,
                    (7800.0, 3000.0),
                    (7550.0, 2750.0, 8050.0, 3250.0),
                ),
            ],
            block_counts: BTreeMap::new(),
            visible: true,
            semantic: LayerSemantic::Quantifiable,
        },
    );
    let mut door_blk = BTreeMap::new();
    door_blk.insert("DOOR_900".into(), 2);
    layers.insert(
        "DOOR".into(),
        LayerStat {
            layer_name: "DOOR".into(),
            entity_count: 2,
            text_count: 0,
            total_length_raw: 0.0,
            closed_regions: Vec::new(),
            block_counts: door_blk,
            visible: true,
            semantic: LayerSemantic::Quantifiable,
        },
    );
    layers.insert(
        "NOTE_文字说明".into(),
        LayerStat {
            layer_name: "NOTE_文字说明".into(),
            entity_count: 5,
            text_count: 5,
            total_length_raw: 0.0,
            closed_regions: Vec::new(),
            block_counts: BTreeMap::new(),
            visible: true,
            semantic: LayerSemantic::NonQuantifiable,
        },
    );
    CadDocument {
        display_name: "内置示例-两室户型平面.dxf".into(),
        source_sha256: "demo-sample-v1".into(),
        primitives,
        layers,
        bounds: (0.0, 0.0, 9000.0, 4200.0),
        view_bounds: Some((0.0, 0.0, 9000.0, 4200.0)),
        raw_entity_count: 16,
        diagnostics: ImportDiagnostics {
            geometry_count: 9,
            closed_count: 4,
            block_count: 2,
            text_count: 5,
            ignored_layer_count: 1,
            unsupported_count: 0,
            ..Default::default()
        },
        note: "内置示例图纸（单位 mm）".into(),
        scale: 0.001,
        unit_source: UnitSource::Manual,
        unit_label: "mm".into(),
        insunits_code: None,
        block_instances: vec![
            BlockInstance {
                layer: "DOOR".into(),
                name: "DOOR_900".into(),
                x: 4500.0,
                y: 0.0,
                parent_instance: None,
                depth: 1,
            },
            BlockInstance {
                layer: "DOOR".into(),
                name: "DOOR_900".into(),
                x: 7200.0,
                y: 4200.0,
                parent_instance: None,
                depth: 1,
            },
        ],
        // 平法标注示例（rebar 解析演示）：梁集中标注 + 柱截面 + 构造筋
        text_items: vec![
            CadTextItem {
                layer: "NOTE_文字说明".into(),
                text: "KL1(2) 300×600".into(),
                x: 2700.0,
                y: 3900.0,
                block_instance: None,
            },
            CadTextItem {
                layer: "NOTE_文字说明".into(),
                text: "Φ8@100/200(2)".into(),
                x: 2700.0,
                y: 3600.0,
                block_instance: None,
            },
            CadTextItem {
                layer: "NOTE_文字说明".into(),
                text: "2Φ25".into(),
                x: 2700.0,
                y: 3300.0,
                block_instance: None,
            },
            CadTextItem {
                layer: "NOTE_文字说明".into(),
                text: "KZ1 600x600".into(),
                x: 1200.0,
                y: 1600.0,
                block_instance: None,
            },
            CadTextItem {
                layer: "NOTE_文字说明".into(),
                text: "G4Φ12".into(),
                x: 7200.0,
                y: 3600.0,
                block_instance: None,
            },
        ],
        underlay: None,
    }
}

fn calc_poly_metrics(pts: &[(f64, f64)], closed: bool) -> (f64, f64) {
    let mut peri = 0.0;
    for w in pts.windows(2) {
        peri += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
    }
    let mut area = 0.0;
    if closed && pts.len() >= 3 {
        let first = pts[0];
        let last = *pts.last().unwrap();
        peri += ((first.0 - last.0).powi(2) + (first.1 - last.1).powi(2)).sqrt();
        let mut s = 0.0;
        for i in 0..pts.len() {
            let j = (i + 1) % pts.len();
            s += pts[i].0 * pts[j].1 - pts[j].0 * pts[i].1;
        }
        area = s.abs() * 0.5;
    }
    (peri, area)
}

// ---------- v1.2.0 图纸交互：稳健范围 / 闭合环编号 / 定位 / 拾取 ----------

pub fn points_bounds(pts: &[(f64, f64)]) -> (f64, f64, f64, f64) {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for &(x, y) in pts {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if min_x.is_finite() {
        (min_x, min_y, max_x, max_y)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    }
}

/// 多边形质心（鞋带公式），退化时用顶点平均
pub fn polygon_centroid(pts: &[(f64, f64)]) -> (f64, f64) {
    if pts.is_empty() {
        return (0.0, 0.0);
    }
    let (mut a2, mut cx, mut cy) = (0.0, 0.0, 0.0);
    for i in 0..pts.len() {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[(i + 1) % pts.len()];
        let cross = x1 * y2 - x2 * y1;
        a2 += cross;
        cx += (x1 + x2) * cross;
        cy += (y1 + y2) * cross;
    }
    if a2.abs() < 1e-9 {
        let n = pts.len() as f64;
        return (
            pts.iter().map(|p| p.0).sum::<f64>() / n,
            pts.iter().map(|p| p.1).sum::<f64>() / n,
        );
    }
    (cx / (3.0 * a2), cy / (3.0 * a2))
}

fn primitive_sample_points(prim: &CadPrimitive, out: &mut Vec<(f64, f64)>) {
    match prim {
        CadPrimitive::Line { x1, y1, x2, y2, .. } => {
            out.push((*x1, *y1));
            out.push((*x2, *y2));
            out.push(((x1 + x2) * 0.5, (y1 + y2) * 0.5));
        }
        CadPrimitive::Polyline { pts, .. } => {
            // 长多段线抽样，避免单条线主导分位数
            let step = (pts.len() / 16).max(1);
            for p in pts.iter().step_by(step) {
                out.push(*p);
            }
            if let Some(last) = pts.last() {
                out.push(*last);
            }
        }
        CadPrimitive::Circle { cx, cy, r, .. } | CadPrimitive::Arc { cx, cy, r, .. } => {
            out.push((*cx, *cy));
            out.push((cx - r, cy - r));
            out.push((cx + r, cy + r));
        }
    }
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (q * (sorted.len() - 1) as f64).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// 稳健主体范围：用图元采样点的分位数 + IQR 围栏裁掉远离主体的离群图元
/// （图框、远处标注、坐标异常点等），避免主体图纸在画布上缩成一小团。
/// 全图范围仍保留在 CadDocument.bounds，界面可切「全范围」查看。
pub fn robust_view_bounds(
    primitives: &[CadPrimitive],
    full: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    let mut pts: Vec<(f64, f64)> = Vec::new();
    for prim in primitives {
        primitive_sample_points(prim, &mut pts);
    }
    pts.retain(|(x, y)| x.is_finite() && y.is_finite() && x.abs() < 1e9 && y.abs() < 1e9);
    if pts.len() < 20 {
        return full;
    }
    let mut xs: Vec<f64> = pts.iter().map(|p| p.0).collect();
    let mut ys: Vec<f64> = pts.iter().map(|p| p.1).collect();
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let fence = |v: &[f64]| -> (f64, f64) {
        let (q1, q3) = (quantile(v, 0.25), quantile(v, 0.75));
        let iqr = (q3 - q1).max(1e-9);
        // 2 倍 IQR 围栏：比经典 1.5 倍宽，主体边缘不被切，远处离群点仍被裁掉。
        // 不用高分位数兜底——离群点本身就会污染 99% 分位数。
        (q1 - 2.0 * iqr, q3 + 2.0 * iqr)
    };
    let (fx0, fx1) = fence(&xs);
    let (fy0, fy1) = fence(&ys);
    // 在围栏内的采样点求实际范围
    let inside: Vec<(f64, f64)> = pts
        .into_iter()
        .filter(|(x, y)| *x >= fx0 && *x <= fx1 && *y >= fy0 && *y <= fy1)
        .collect();
    if inside.len() < 10 {
        return full;
    }
    let b = points_bounds(&inside);
    // 裁剪结果若与全图几乎一样或退化，直接用全图
    if (b.2 - b.0) < 1e-6 || (b.3 - b.1) < 1e-6 {
        return full;
    }
    b
}

/// 闭合环全局编号引用：编号跨图层统一递增（#1 #2 …），
/// 画布徽章、右侧量测列表、计算书来源标签共用同一编号，一一对应。
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedRegionRef {
    pub number: usize,
    pub layer: String,
    pub region_index: usize,
    pub center: (f64, f64),
    pub bounds: (f64, f64, f64, f64),
    pub area_raw: f64,
    pub perimeter_raw: f64,
    /// 所属图层的构件类别（墙/柱/梁…），列表与徽章着色用
    pub category: ComponentCategory,
}

pub fn closed_region_refs(doc: &CadDocument) -> Vec<ClosedRegionRef> {
    let mut out = Vec::new();
    let mut n = 0usize;
    for (lname, stat) in &doc.layers {
        for (ri, reg) in stat.closed_regions.iter().enumerate() {
            n += 1;
            out.push(ClosedRegionRef {
                number: n,
                layer: lname.clone(),
                region_index: ri,
                center: reg.center,
                bounds: reg.bounds,
                area_raw: reg.area_raw,
                perimeter_raw: reg.perimeter_raw,
                category: classify_layer_category(lname),
            });
        }
    }
    out
}

pub fn region_global_number(doc: &CadDocument, layer: &str, region_index: usize) -> Option<usize> {
    // beta.26 前缀和 O(图层数)：旧版每调用全量构造闭合环表，
    // 图层列表每行调用一次形成 O(行数×环数) 每帧重建（真图
    // 1009 环）。编号口径与 closed_region_refs 一致：按 layers
    // BTreeMap 顺序逐层累加闭合环数。
    let mut base = 0usize;
    for (name, stat) in &doc.layers {
        if name == layer {
            return (region_index < stat.closed_regions.len()).then_some(base + region_index + 1);
        }
        base += stat.closed_regions.len();
    }
    None
}

pub fn layer_bounds(doc: &CadDocument, layer: &str) -> Option<(f64, f64, f64, f64)> {
    let mut pts: Vec<(f64, f64)> = Vec::new();
    for prim in &doc.primitives {
        let l = match prim {
            CadPrimitive::Line { layer, .. }
            | CadPrimitive::Polyline { layer, .. }
            | CadPrimitive::Circle { layer, .. }
            | CadPrimitive::Arc { layer, .. } => layer.as_str(),
        };
        if l == layer {
            primitive_sample_points(prim, &mut pts);
        }
    }
    if pts.is_empty() {
        None
    } else {
        Some(points_bounds(&pts))
    }
}

/// 范围外扩（定位时留边距）：按跨度比例外扩并保证最小跨度，避免小环放大过头
pub fn pad_bounds(b: (f64, f64, f64, f64), frac: f64, min_span: f64) -> (f64, f64, f64, f64) {
    let (cx, cy) = ((b.0 + b.2) * 0.5, (b.1 + b.3) * 0.5);
    let sx = ((b.2 - b.0) * (1.0 + 2.0 * frac)).max(min_span);
    let sy = ((b.3 - b.1) * (1.0 + 2.0 * frac)).max(min_span);
    (cx - sx * 0.5, cy - sy * 0.5, cx + sx * 0.5, cy + sy * 0.5)
}

/// 点击拾取：找距点击点最近的闭合环（点在环范围内距离为 0），
/// max_dist 为图纸坐标容差；同距时优先面积小的（内环优先于外环）。
pub fn nearest_closed_region(
    doc: &CadDocument,
    wx: f64,
    wy: f64,
    max_dist: f64,
) -> Option<ClosedRegionRef> {
    let mut best: Option<(f64, ClosedRegionRef)> = None;
    for r in closed_region_refs(doc) {
        if !doc.layers.get(&r.layer).map(|l| l.visible).unwrap_or(true) {
            continue;
        }
        let dx = (r.bounds.0 - wx).max(wx - r.bounds.2).max(0.0);
        let dy = (r.bounds.1 - wy).max(wy - r.bounds.3).max(0.0);
        let dist = (dx * dx + dy * dy).sqrt();
        if dist > max_dist {
            continue;
        }
        let better = match &best {
            None => true,
            Some((bd, br)) => {
                dist < bd - 1e-9 || ((dist - bd).abs() <= 1e-9 && r.area_raw < br.area_raw)
            }
        };
        if better {
            best = Some((dist, r));
        }
    }
    best.map(|(_, r)| r)
}

/// 闭合环徽章聚合阈值：环数超过此值时 Auto 模式只画选中+悬停徽章，
/// 避免真实大图上百个编号徽章糊成一片、拖慢重绘。
pub const BADGE_AGGREGATE_THRESHOLD: usize = 100;

/// 闭合环编号徽章显示策略（`CadRenderOptions::badge_mode`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BadgeMode {
    /// 环数 <= [`BADGE_AGGREGATE_THRESHOLD`] 全画；超过只画选中+悬停。
    #[default]
    Auto,
    /// 无论环数多少全画（拖拽快速预览时仍只画选中+悬停，保流畅）。
    All,
    /// 始终只画选中+悬停。
    SelectedAndHover,
}

/// 徽章可见性纯函数：`count` 为闭合环总数，`selected`/`hover` 为
/// 环在 `closed_region_refs(doc)` 中的下标（非全局编号 #n）。
/// 环数 <= 阈值全画；超过只画选中与悬停（越界下标忽略）。
/// 返回长度恒为 `count`，选中环在聚合模式下必画。
pub fn badge_visibility(count: usize, selected: Option<usize>, hover: Option<usize>) -> Vec<bool> {
    if count <= BADGE_AGGREGATE_THRESHOLD {
        return vec![true; count];
    }
    let mut visible = vec![false; count];
    for idx in [selected, hover].into_iter().flatten() {
        if idx < count {
            visible[idx] = true;
        }
    }
    visible
}

/// 结合显示策略与快速预览的徽章可见性（渲染内部用）：
/// 快速预览或 SelectedAndHover 只画选中+悬停；All 全画；Auto 走阈值聚合。
fn badge_visibility_for(
    mode: BadgeMode,
    count: usize,
    selected: Option<usize>,
    hover: Option<usize>,
    fast_preview: bool,
) -> Vec<bool> {
    if fast_preview || mode == BadgeMode::SelectedAndHover {
        // 借聚合分支实现「只画选中+悬停」：count 超阈值时即此语义，
        // count 小时手动构造，避免与 badge_visibility 逻辑分叉
        let mut visible = vec![false; count];
        for idx in [selected, hover].into_iter().flatten() {
            if idx < count {
                visible[idx] = true;
            }
        }
        visible
    } else if mode == BadgeMode::All {
        vec![true; count]
    } else {
        badge_visibility(count, selected, hover)
    }
}

/// 几何/平法标记小点抽稀的最小屏幕间距（渲染像素）：默认（编号徽章
/// 开关关）未选中/未悬停标记只画小圆点，且与已保留小点（及选中/
/// 悬停徽章中心）的屏幕距离小于此值时不画，避免密密麻麻遮挡图纸；
/// 放大后屏幕间距变大，保留的小点自然变多。
pub const MARKER_DOT_MIN_SPACING_PX: f64 = 28.0;

/// 编号徽章开关开（全部显示）时最多画的标记徽章数（选中/悬停不受此
/// 限，定位必达）；与 beta.27 以前的 500 上限一致，防超大图重绘卡顿。
pub const MARKER_BADGE_MAX: usize = 500;

/// 单个几何/平法标记的画法（见 [`marker_badge_styles`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerBadgeStyle {
    /// 菱形 + 编号徽章（选中放大红色、悬停琥珀、其余按勾选着色）
    Badge,
    /// 半透明小圆点（半径 <=3px），不画编号
    Dot,
    /// 不画
    Hidden,
}

/// 几何/平法标记可见性纯函数：`screen_points` 为各标记的屏幕坐标
/// （渲染像素，与 `rebar_markers` 同序），`selected`/`hover` 为标记
/// 下标（越界忽略），`canvas_w`/`canvas_h` 为画布像素尺寸。
///
/// - 选中/悬停恒为 [`MarkerBadgeStyle::Badge`]（定位/悬停必达，
///   快速预览与 500 上限都不例外）；
/// - `fast_preview`（拖拽中）：其余全 Hidden，保流畅；
/// - `show_all`（编号徽章开关开）：其余前 [`MARKER_BADGE_MAX`] 个
///   Badge，超出 Hidden；
/// - 默认（开关关）：其余按屏幕间距抽稀为 Dot——贪心按下标顺序
///   保留，与已保留点及选中/悬停中心距离 < [`MARKER_DOT_MIN_SPACING_PX`]
///   的不画；画布外（容差 4px）的点 Hidden 且不占用间距名额，
///   免得画布外标记挤掉边缘可见点。放大后间距变大、Dot 变多。
///
/// 返回长度恒为 `screen_points.len()`。网格哈希查邻居，复杂度近线性，
/// 候选上万也不拖慢重绘。
pub fn marker_badge_styles(
    screen_points: &[(f64, f64)],
    canvas_w: f64,
    canvas_h: f64,
    selected: Option<usize>,
    hover: Option<usize>,
    show_all: bool,
    fast_preview: bool,
) -> Vec<MarkerBadgeStyle> {
    let count = screen_points.len();
    let mut styles = vec![MarkerBadgeStyle::Hidden; count];
    for idx in [selected, hover].into_iter().flatten() {
        if idx < count {
            styles[idx] = MarkerBadgeStyle::Badge;
        }
    }
    if fast_preview {
        return styles;
    }
    if show_all {
        for (i, style) in styles.iter_mut().enumerate() {
            if i < MARKER_BADGE_MAX {
                *style = MarkerBadgeStyle::Badge;
            }
        }
        return styles;
    }
    // 默认抽稀小点：网格边长=最小间距，只查 3x3 相邻格内的已保留点
    let spacing = MARKER_DOT_MIN_SPACING_PX;
    let cell_of = |p: (f64, f64)| {
        (
            (p.0 / spacing).floor() as i64,
            (p.1 / spacing).floor() as i64,
        )
    };
    let mut kept: std::collections::HashMap<(i64, i64), Vec<(f64, f64)>> =
        std::collections::HashMap::new();
    let reserve = |kept: &mut std::collections::HashMap<(i64, i64), Vec<(f64, f64)>>,
                   p: (f64, f64)| {
        if p.0.is_finite() && p.1.is_finite() {
            kept.entry(cell_of(p)).or_default().push(p);
        }
    };
    // 选中/悬停徽章中心先占位，其 28px 内不再画小点（免得贴徽章）
    for idx in [selected, hover].into_iter().flatten() {
        if idx < count {
            reserve(&mut kept, screen_points[idx]);
        }
    }
    for (i, &p) in screen_points.iter().enumerate() {
        if styles[i] == MarkerBadgeStyle::Badge {
            continue;
        }
        if !p.0.is_finite()
            || !p.1.is_finite()
            || p.0 < -4.0
            || p.1 < -4.0
            || p.0 > canvas_w + 4.0
            || p.1 > canvas_h + 4.0
        {
            continue;
        }
        let (cx, cy) = cell_of(p);
        let mut too_close = false;
        'neighbors: for gx in (cx - 1)..=(cx + 1) {
            for gy in (cy - 1)..=(cy + 1) {
                if let Some(points) = kept.get(&(gx, gy)) {
                    for &q in points {
                        let (dx, dy) = (p.0 - q.0, p.1 - q.1);
                        if dx * dx + dy * dy < spacing * spacing {
                            too_close = true;
                            break 'neighbors;
                        }
                    }
                }
            }
        }
        if !too_close {
            styles[i] = MarkerBadgeStyle::Dot;
            reserve(&mut kept, p);
        }
    }
    styles
}

/// 渲染选项：focus_bounds 有值时画布缩放定位到该范围（闭合环/图层/全图）
#[derive(Debug, Clone)]
pub struct CadRenderOptions {
    pub zoom: f64,
    pub pan_x_frac: f64,
    pub pan_y_frac: f64,
    pub highlight_layer: Option<String>,
    pub focus_bounds: Option<(f64, f64, f64, f64)>,
    /// 选中的闭合环 (图层, 环序号)：画红色徽章 + 范围框，聚合模式下必画
    pub selected_region: Option<(String, usize)>,
    /// 鼠标悬停的闭合环 (图层, 环序号)，由 app 按指针位置拾取后传入：
    /// 画类别色徽章 + 琥珀色范围框；环数 >100 聚合时与选中环一同保留，
    /// 其余徽章不画。None=无悬停。
    pub hover_region: Option<(String, usize)>,
    pub show_region_badges: bool,
    /// 徽章显示策略：默认 Auto（>100 个环只画选中+悬停，<=100 全画）
    pub badge_mode: BadgeMode,
    /// 类别筛选：Some(墙) 时只突出墙体，其余压到极淡；None=全部按类别着色
    pub category_filter: Option<ComponentCategory>,
    /// 拖拽中快速预览：关抗锯齿、降圆弧段数、只画选中徽章，松手后全量重绘
    pub fast_preview: bool,
    /// beta.8 平法标注画布标记 (x, y, 是否勾选)：菱形+序号徽章，
    /// 与右侧平法列表序号对应；空=不画
    pub rebar_markers: Vec<(f64, f64, bool)>,
    /// 平法列表中定位选中的标注下标（红色放大标记）
    pub rebar_selected: Option<usize>,
    /// 鼠标悬停的几何/平法标记下标（`rebar_markers` 通道内下标，
    /// 由 app 按指针位置拾取后传入）：琥珀菱形+编号徽章；
    /// 编号徽章开关关时与选中标记一同保留，其余只画抽稀小点。
    /// None=无悬停。
    pub rebar_hover: Option<usize>,
    /// 编号徽章开关（beta.28，默认 false）：false=几何/平法标记
    /// 只画选中/悬停编号徽章，未选中按屏幕间距抽稀为小圆点
    /// （见 [`marker_badge_styles`]），不再密密麻麻遮挡图纸；
    /// true=全部画编号徽章（上限 [`MARKER_BADGE_MAX`]，选中/悬停
    /// 不受限）。闭合环徽章由 app 同步映射到 `badge_mode`
    /// （关=SelectedAndHover，开=Auto）。
    pub show_all_marker_badges: bool,
    /// beta.12 手动描量叠加标记（描长/描面积）：世界坐标顶点序列，
    /// 画顶点圆点 + 连线；空=不画。坐标系与图元一致（图片图纸为像素
    /// 坐标、扫描 PDF 为 pt 坐标），由 app 按点击反算后传入。
    pub manual_points: Vec<(f64, f64)>,
    /// 描面积闭合：true 时末点回连首点且多边形半透明填充
    pub manual_closed: bool,
    /// beta.17 复核着色开关：true=构件按类别着色+未认领墙线标红；
    /// false=按图元原始 ACI 颜色绘制。默认 true（与既有行为一致）。
    pub review_coloring: bool,
    /// 未被任何墙候选认领的墙层图元下标（复核着色标红，见
    /// sheet_scope::unclaimed_wall_primitives）；空=不标红。
    pub unclaimed_prims: std::collections::HashSet<usize>,
    /// 当前分幅范围框（图纸坐标）：画布画青色虚线框示意算量范围。
    pub scope_bounds: Option<(f64, f64, f64, f64)>,
    /// 逐笔墙段高亮（v1.3.0-beta.1）：定位逐笔行时圈出该段——
    /// 粗红线+端点圆+中点标签（如 `W001 L8.94m T200`），画在
    /// 最上层；平移/缩放/切图幅后由 app 持续传入同一段保持高亮。
    /// 空=不画。坐标为图纸原始坐标。
    pub highlight_segments: Vec<HighlightSegment>,
}

/// 一条待高亮的墙段（见 [`CadRenderOptions::highlight_segments`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct HighlightSegment {
    /// 段端点 a（图纸原始坐标）
    pub a: (f64, f64),
    /// 段端点 b（图纸原始坐标）
    pub b: (f64, f64),
    /// 中点标签（ASCII，如 `W001 L8.94m T200`；非 ASCII 字符
    /// 画布小字库不支持时以 `?` 显示，完整信息在 app 右栏）
    pub label: String,
}

impl Default for CadRenderOptions {
    fn default() -> Self {
        Self {
            zoom: 0.0,
            pan_x_frac: 0.0,
            pan_y_frac: 0.0,
            highlight_layer: None,
            focus_bounds: None,
            selected_region: None,
            hover_region: None,
            show_region_badges: false,
            badge_mode: BadgeMode::Auto,
            category_filter: None,
            fast_preview: false,
            rebar_markers: Vec::new(),
            rebar_selected: None,
            rebar_hover: None,
            show_all_marker_badges: false,
            manual_points: Vec::new(),
            manual_closed: false,
            review_coloring: true,
            unclaimed_prims: std::collections::HashSet::new(),
            scope_bounds: None,
            highlight_segments: Vec::new(),
        }
    }
}

/// 画布变换：返回 (scale, 世界中心)；渲染与点击反算共用，保证坐标一致
pub fn view_transform(
    doc: &CadDocument,
    width: u32,
    height: u32,
    opts: &CadRenderOptions,
) -> (f64, (f64, f64)) {
    let base = opts
        .focus_bounds
        .unwrap_or_else(|| doc.effective_view_bounds());
    let span_x = (base.2 - base.0).max(1.0);
    let span_y = (base.3 - base.1).max(1.0);
    // 边距按宽度等比（960 时为 32）：低清预览 640x400 与逻辑
    // 960x600 几何完全一致，换帧不跳位、拾取反算不变
    let pad = 32.0 * (width.min(960)) as f64 / 960.0;
    let zoom = if opts.zoom <= 0.0 { 1.0 } else { opts.zoom };
    let scale = ((width as f64 - 2.0 * pad) / span_x).min((height as f64 - 2.0 * pad) / span_y)
        * zoom.clamp(0.2, 20.0);
    let center = (
        (base.0 + base.2) * 0.5 + opts.pan_x_frac * span_x,
        (base.1 + base.3) * 0.5 + opts.pan_y_frac * span_y,
    );
    (scale, center)
}

/// 画布像素坐标 -> 图纸世界坐标（点击拾取反算）
pub fn screen_to_world(
    doc: &CadDocument,
    width: u32,
    height: u32,
    opts: &CadRenderOptions,
    sx: f64,
    sy: f64,
) -> (f64, f64) {
    let (scale, (cx_w, cy_w)) = view_transform(doc, width, height, opts);
    (
        cx_w + (sx - width as f64 * 0.5) / scale,
        cy_w - (sy - height as f64 * 0.5) / scale,
    )
}

fn aci_to_rgba(idx: i16) -> (u8, u8, u8) {
    match idx {
        1 => (240, 82, 82),
        2 => (245, 210, 66),
        3 => (78, 201, 110),
        4 => (78, 201, 214),
        5 => (86, 156, 245),
        6 => (214, 112, 214),
        8 | 9 => (145, 152, 165),
        _ => (220, 226, 236),
    }
}

pub fn render_cad_preview_png(
    doc: &CadDocument,
    out_png: &Path,
    width: u32,
    height: u32,
    zoom: f64,
    pan_x_frac: f64,
    pan_y_frac: f64,
    highlight_layer: Option<&str>,
) -> Result<(), String> {
    let opts = CadRenderOptions {
        zoom,
        pan_x_frac,
        pan_y_frac,
        highlight_layer: highlight_layer.map(|s| s.to_string()),
        focus_bounds: None,
        selected_region: None,
        hover_region: None,
        show_region_badges: true,
        badge_mode: BadgeMode::Auto,
        category_filter: None,
        fast_preview: false,
        rebar_markers: Vec::new(),
        rebar_selected: None,
        rebar_hover: None,
        show_all_marker_badges: false,
        manual_points: Vec::new(),
        manual_closed: false,
        review_coloring: true,
        unclaimed_prims: HashSet::new(),
        scope_bounds: None,
        highlight_segments: Vec::new(),
    };
    render_cad_preview_png_ex(doc, out_png, width, height, &opts)
}

pub fn render_cad_preview_png_ex(
    doc: &CadDocument,
    out_png: &Path,
    width: u32,
    height: u32,
    opts: &CadRenderOptions,
) -> Result<(), String> {
    // 旧签名兼容：不画图块标记，输出与此前一致
    render_cad_preview_png_with_blocks(doc, out_png, width, height, opts, &HashSet::new(), false)
}

/// 带图块实例标记的渲染：excluded_blocks 为被排除图块的实例索引集合
/// （索引见 block_instance_refs / CadDocument.block_instances 位置），
/// 在其插入点画灰圈 + 红色 X，任何模式下都画（拖拽快速预览也不丢排除状态）；
/// show_block_markers 为 true 时，正常图块画小圆点标记（快速预览时跳过，
/// 且最多画 2000 个防大图糊成一片，被排除标记不受此限）。
/// 图块所在图层不可见时不画标记（与图元显隐一致）。
pub fn render_cad_preview_png_with_blocks(
    doc: &CadDocument,
    out_png: &Path,
    width: u32,
    height: u32,
    opts: &CadRenderOptions,
    excluded_blocks: &HashSet<usize>,
    show_block_markers: bool,
) -> Result<(), String> {
    // 大图（图元数达阈值）静态图元层走分块离屏缓存，小图全量直绘；
    // 公开签名与 app 侧调用不变，缓存细节见 tile_cache 模块文档。
    let use_tile_cache = doc.primitives.len() >= tile_cache::MIN_PRIMITIVES_FOR_CACHE;
    let pixmap = render_cad_pixmap(
        doc,
        width,
        height,
        opts,
        excluded_blocks,
        show_block_markers,
        use_tile_cache,
    )?;
    pixmap
        .save_png(out_png)
        .map_err(|e| format!("保存图纸预览图失败: {e}"))?;
    Ok(())
}

/// 渲染到 pixmap（内部）：底图 -> 静态图元层（分块缓存或直绘）->
/// 动态层（徽章/图块/平法/描量标记每帧重绘）。
fn render_cad_pixmap(
    doc: &CadDocument,
    width: u32,
    height: u32,
    opts: &CadRenderOptions,
    excluded_blocks: &HashSet<usize>,
    show_block_markers: bool,
    use_tile_cache: bool,
) -> Result<tiny_skia::Pixmap, String> {
    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("创建画布失败")?;
    pixmap.fill(tiny_skia::Color::from_rgba8(30, 34, 42, 255)); // #1E222A

    let visible_layers: HashSet<&str> = doc
        .layers
        .iter()
        .filter(|(_, l)| l.visible)
        .map(|(k, _)| k.as_str())
        .collect();
    let (scale, (cx_w, cy_w)) = view_transform(doc, width, height, opts);
    let (cx_s, cy_s) = (width as f64 * 0.5, height as f64 * 0.5);
    let to_s = |wx: f64, wy: f64| -> (f32, f32) {
        (
            (cx_s + (wx - cx_w) * scale) as f32,
            (cy_s - (wy - cy_w) * scale) as f32,
        )
    };

    // 图片底图最先画（衬在图元之下）：图层「图片底图」隐藏时不画
    draw_underlay(
        &mut pixmap,
        doc,
        scale,
        (cx_w, cy_w),
        (cx_s, cy_s),
        opts.fast_preview,
    );

    // 图层 -> 类别缓存，避免每个图元重复分类
    let layer_cat: std::collections::HashMap<&str, ComponentCategory> = doc
        .layers
        .keys()
        .map(|k| (k.as_str(), classify_layer_category(k)))
        .collect();
    // 静态图元层：分块离屏缓存（大图）或全量直绘（小图/回退）。
    // 高亮在缓存路径为动态叠加层、直绘路径烘焙着色，见 tile_cache。
    tile_cache::draw_static_primitives(
        &mut pixmap,
        doc,
        opts,
        &visible_layers,
        &layer_cat,
        scale,
        (cx_w, cy_w),
        (cx_s, cy_s),
        use_tile_cache,
    );

    // 闭合环编号徽章：编号与右侧量测列表、计算书来源标签一一对应。
    // 聚合策略：环数 >100（Auto）或快速预览时只画选中+悬停徽章，
    // 避免徽章糊成一片；选中环必画（见 badge_visibility）。
    if opts.show_region_badges {
        let refs = closed_region_refs(doc);
        let pos_of = |target: &Option<(String, usize)>| {
            target.as_ref().and_then(|(l, i)| {
                refs.iter()
                    .position(|r| &r.layer == l && r.region_index == *i)
            })
        };
        let visibility = badge_visibility_for(
            opts.badge_mode,
            refs.len(),
            pos_of(&opts.selected_region),
            pos_of(&opts.hover_region),
            opts.fast_preview,
        );
        for (idx, r) in refs.iter().enumerate() {
            if !visible_layers.contains(r.layer.as_str()) {
                continue;
            }
            let is_sel = opts
                .selected_region
                .as_ref()
                .map(|(l, i)| l == &r.layer && *i == r.region_index)
                .unwrap_or(false);
            let is_hover = !is_sel
                && opts
                    .hover_region
                    .as_ref()
                    .map(|(l, i)| l == &r.layer && *i == r.region_index)
                    .unwrap_or(false);
            if !visibility[idx] && !is_sel {
                continue;
            }
            // beta.30 B4：徽章偏到环 bounds 右上角，不压环心挡图纸
            let (sx, sy) = to_s(r.bounds.2, r.bounds.3);
            let (sx, sy) = (
                (sx + 2.0).clamp(10.0, (width as f32 - 10.0).max(10.0)),
                (sy - 2.0).clamp(10.0, (height as f32 - 10.0).max(10.0)),
            );
            if sx < -20.0 || sy < -20.0 || sx > width as f32 + 20.0 || sy > height as f32 + 20.0 {
                continue;
            }
            if is_sel || is_hover {
                // 选中环红范围框 / 悬停环琥珀范围框（细一档，与选中区分）
                let p1 = to_s(r.bounds.0, r.bounds.3);
                let p2 = to_s(r.bounds.2, r.bounds.1);
                let mut pb = tiny_skia::PathBuilder::new();
                pb.move_to(p1.0, p1.1);
                pb.line_to(p2.0, p1.1);
                pb.line_to(p2.0, p2.1);
                pb.line_to(p1.0, p2.1);
                pb.close();
                if let Some(path) = pb.finish() {
                    let mut paint = tiny_skia::Paint::default();
                    let (br, bg, bb) = if is_sel {
                        (248, 113, 113)
                    } else {
                        (251, 191, 36)
                    };
                    paint.set_color(tiny_skia::Color::from_rgba8(br, bg, bb, 255));
                    paint.anti_alias = true;
                    pixmap.stroke_path(
                        &path,
                        &paint,
                        &tiny_skia::Stroke {
                            width: if is_sel { 2.4 } else { 1.6 },
                            ..Default::default()
                        },
                        tiny_skia::Transform::identity(),
                        None,
                    );
                }
            }
            // B3：类别筛选时非该类别环徽章同步压到35%
            let badge_alpha = match opts.category_filter {
                Some(f) if f != r.category && !is_sel && !is_hover => 89,
                _ => 240,
            };
            draw_number_badge_alpha(
                &mut pixmap,
                sx,
                sy,
                r.number,
                is_sel,
                r.category.color_rgb(),
                badge_alpha,
            );
        }
    }

    // 图块实例标记（画在最上层）：被排除=灰圈+红 X，正常=小圆点（可选）
    if show_block_markers || !excluded_blocks.is_empty() {
        let mut normal_drawn = 0usize;
        for (i, b) in doc.block_instances.iter().enumerate() {
            if !visible_layers.contains(b.layer.as_str()) {
                continue;
            }
            let excluded = excluded_blocks.contains(&i);
            if !excluded && (!show_block_markers || opts.fast_preview || normal_drawn >= 2000) {
                continue;
            }
            let (sx, sy) = to_s(b.x, b.y);
            if sx < -24.0 || sy < -24.0 || sx > width as f32 + 24.0 || sy > height as f32 + 24.0 {
                continue;
            }
            if excluded {
                draw_excluded_block_marker(&mut pixmap, sx, sy);
            } else {
                normal_drawn += 1;
                draw_block_marker(&mut pixmap, sx, sy);
            }
        }
    }
    // beta.8 平法标注标记（最上层）：勾选=紫菱形，未勾选=灰菱形，
    // 定位选中=红菱形放大；序号徽章与右侧平法/几何列表一一对应。
    // beta.28 编号徽章开关默认关：只画选中/悬停徽章，未选中按屏幕
    // 间距抽稀为半透明小圆点（放大后小点变多），不再密密麻麻遮挡
    // 图纸；开关开=全部徽章（上限 MARKER_BADGE_MAX）。快速预览
    // （画布拖拽平移）时只画选中/悬停徽章，避免大图标记拖慢重绘。
    let marker_screen: Vec<(f64, f64)> = opts
        .rebar_markers
        .iter()
        .map(|&(mx, my, _)| {
            let (sx, sy) = to_s(mx, my);
            (sx as f64, sy as f64)
        })
        .collect();
    let marker_styles = marker_badge_styles(
        &marker_screen,
        width as f64,
        height as f64,
        opts.rebar_selected,
        opts.rebar_hover,
        opts.show_all_marker_badges,
        opts.fast_preview,
    );
    for (i, &(mx, my, checked)) in opts.rebar_markers.iter().enumerate() {
        let style = marker_styles[i];
        if style == MarkerBadgeStyle::Hidden {
            continue;
        }
        let is_sel = opts.rebar_selected == Some(i);
        let is_hover = !is_sel && opts.rebar_hover == Some(i);
        let (sx, sy) = to_s(mx, my);
        if sx < -30.0 || sy < -30.0 || sx > width as f32 + 30.0 || sy > height as f32 + 30.0 {
            continue;
        }
        if style == MarkerBadgeStyle::Dot {
            // 未选中小点：勾选紫/未勾选灰，半透明不遮图纸
            let (cr, cg, cb) = if checked {
                (167, 139, 250)
            } else {
                (148, 163, 184)
            };
            draw_marker_dot(&mut pixmap, sx, sy, (cr, cg, cb));
            continue;
        }
        let r = if is_sel {
            13.0f32
        } else if is_hover {
            11.0
        } else {
            9.0
        };
        let (cr, cg, cb) = if is_sel {
            (220, 38, 38)
        } else if is_hover {
            (251, 191, 36) // 琥珀，与闭合环悬停框同色
        } else if checked {
            (167, 139, 250)
        } else {
            (148, 163, 184)
        };
        let mut pb = tiny_skia::PathBuilder::new();
        pb.move_to(sx, sy - r);
        pb.line_to(sx + r, sy);
        pb.line_to(sx, sy + r);
        pb.line_to(sx - r, sy);
        pb.close();
        if let Some(path) = pb.finish() {
            let mut fill = tiny_skia::Paint::default();
            fill.set_color(tiny_skia::Color::from_rgba8(cr, cg, cb, 235));
            fill.anti_alias = true;
            pixmap.fill_path(
                &path,
                &fill,
                tiny_skia::FillRule::Winding,
                tiny_skia::Transform::identity(),
                None,
            );
            let mut ring = tiny_skia::Paint::default();
            ring.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
            ring.anti_alias = true;
            pixmap.stroke_path(
                &path,
                &ring,
                &tiny_skia::Stroke {
                    width: 1.6,
                    ..Default::default()
                },
                tiny_skia::Transform::identity(),
                None,
            );
        }
        draw_number_badge(
            &mut pixmap,
            sx + r + 8.0,
            sy - r - 4.0,
            i + 1,
            is_sel,
            (cr, cg, cb),
        );
    }
    // beta.12 手动描量标记（最上层）：顶点圆点 + 连线 + 闭合半透明填充
    draw_manual_points(&mut pixmap, opts, &to_s);
    // beta.17 分幅范围框：青色粗框示意当前算量范围
    if let Some(b) = opts.scope_bounds {
        let (x0, y1) = to_s(b.0, b.1);
        let (x1, y0) = to_s(b.2, b.3);
        let mut pb = tiny_skia::PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y0);
        pb.line_to(x1, y1);
        pb.line_to(x0, y1);
        pb.close();
        if let Some(path) = pb.finish() {
            let mut paint = tiny_skia::Paint::default();
            paint.set_color(tiny_skia::Color::from_rgba8(34, 211, 238, 255));
            paint.anti_alias = true;
            pixmap.stroke_path(
                &path,
                &paint,
                &tiny_skia::Stroke {
                    width: 2.6,
                    ..Default::default()
                },
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
    // beta.3 聚焦压暗：有逐笔段高亮且非拖拽预览时，非目标图元
    // 压到约 28% 亮度（半透明深色罩），目标段随后高对比描粗；
    // 预览（fast_preview）不压暗，走轻量变换避免卡顿
    if !opts.highlight_segments.is_empty() && !opts.fast_preview {
        let mut pb = tiny_skia::PathBuilder::new();
        pb.push_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, width as f32, height as f32).unwrap());
        if let Some(path) = pb.finish() {
            let mut paint = tiny_skia::Paint::default();
            paint.set_color(tiny_skia::Color::from_rgba8(10, 14, 20, 184));
            pixmap.fill_path(
                &path,
                &paint,
                tiny_skia::FillRule::Winding,
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
    draw_highlight_segments(&mut pixmap, opts, &to_s, width, height);
    Ok(pixmap)
}

/// 单元测试入口：强制分块缓存/直绘渲染到 pixmap 做像素对比。
#[cfg(test)]
pub(crate) fn render_cad_pixmap_for_test(
    doc: &CadDocument,
    width: u32,
    height: u32,
    opts: &CadRenderOptions,
    use_tile_cache: bool,
) -> tiny_skia::Pixmap {
    render_cad_pixmap(
        doc,
        width,
        height,
        opts,
        &HashSet::new(),
        false,
        use_tile_cache,
    )
    .unwrap()
}

thread_local! {
    /// 底图 PNG 解码缓存（单张）：拖拽重绘时避免每帧重复 base64+PNG 解码
    /// 大图。键为 png_base64 的 FNV-1a 哈希 + 尺寸，换图自动失效。
    static UNDERLAY_PIXMAP_CACHE: std::cell::RefCell<Option<(u64, tiny_skia::Pixmap)>> =
        const { std::cell::RefCell::new(None) };
}

/// 画图片底图：bounds 世界 y 向上、图片行向下，故图片顶行映射到
/// bounds.3 的屏幕位置（靠上），行向下对应屏幕 y 增大，变换为
/// scale(sx, +sy) + translate(左上角屏幕坐标)（屏幕坐标系内无需负高，
/// y 翻转已含在 bounds.3 -> 屏幕顶的映射里）。半透明压暗衬底，
/// 保证其上图元/描量标记醒目。底图数据损坏时静默跳过（不阻断渲染）。
fn draw_underlay(
    pixmap: &mut tiny_skia::Pixmap,
    doc: &CadDocument,
    scale: f64,
    center: (f64, f64),
    canvas_center: (f64, f64),
    fast_preview: bool,
) {
    let Some(underlay) = &doc.underlay else {
        return;
    };
    if !doc
        .layers
        .get(UNDERLAY_LAYER_NAME)
        .map(|l| l.visible)
        .unwrap_or(true)
    {
        return;
    }
    let b = underlay.bounds;
    if ![b.0, b.1, b.2, b.3].iter().all(|v| v.is_finite()) || b.2 <= b.0 || b.3 <= b.1 {
        return;
    }
    // FNV-1a 哈希作缓存键（比 PNG 解码便宜两个数量级）
    let mut key: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in underlay.png_base64.as_bytes() {
        key ^= byte as u64;
        key = key.wrapping_mul(0x0000_0100_0000_01b3);
    }
    key ^= (underlay.width_px as u64) << 32 | underlay.height_px as u64;
    UNDERLAY_PIXMAP_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.as_ref().map(|(k, _)| *k) != Some(key) {
            let decoded = underlay
                .png_bytes()
                .ok()
                .and_then(|bytes| tiny_skia::Pixmap::decode_png(&bytes).ok());
            *cache = decoded.map(|pm| (key, pm));
        }
        let Some((_, src)) = cache.as_ref() else {
            return;
        };
        if src.width() == 0 || src.height() == 0 {
            return;
        }
        let sx = ((b.2 - b.0) * scale / src.width() as f64) as f32;
        let sy = ((b.3 - b.1) * scale / src.height() as f64) as f32;
        // 左上角屏幕坐标：世界 (bounds.0, bounds.3)
        let tx = (canvas_center.0 + (b.0 - center.0) * scale) as f32;
        let ty = (canvas_center.1 - (b.3 - center.1) * scale) as f32;
        if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
            return;
        }
        // 完全在画布外则跳过
        let (sw, sh) = (src.width() as f32 * sx, src.height() as f32 * sy);
        if tx + sw < 0.0
            || ty + sh < 0.0
            || tx > pixmap.width() as f32
            || ty > pixmap.height() as f32
        {
            return;
        }
        let paint = tiny_skia::PixmapPaint {
            opacity: 0.82,
            quality: if fast_preview {
                tiny_skia::FilterQuality::Nearest
            } else {
                tiny_skia::FilterQuality::Bilinear
            },
            ..Default::default()
        };
        pixmap.draw_pixmap(
            0,
            0,
            src.as_ref(),
            &paint,
            tiny_skia::Transform {
                sx,
                kx: 0.0,
                ky: 0.0,
                sy,
                tx,
                ty,
            },
            None,
        );
    });
}

/// v1.3.0-beta.1 逐笔墙段高亮：半透明粗光晕 + 红色粗线圈出整段，
/// 两端点白环红心圆，中点上方红底白字标签（如 `W001 L8.94m T200`）。
/// 标签用 3x5 小字库绘制（仅 ASCII 大写/数字/常用符号，小写转大写，
/// 其余以 `?` 显示）；标签位置钳制在画布内，段在画布外时不画。
fn draw_highlight_segments(
    pixmap: &mut tiny_skia::Pixmap,
    opts: &CadRenderOptions,
    to_s: &dyn Fn(f64, f64) -> (f32, f32),
    width: u32,
    height: u32,
) {
    for seg in &opts.highlight_segments {
        if !(seg.a.0.is_finite()
            && seg.a.1.is_finite()
            && seg.b.0.is_finite()
            && seg.b.1.is_finite())
        {
            continue;
        }
        let p1 = to_s(seg.a.0, seg.a.1);
        let p2 = to_s(seg.b.0, seg.b.1);
        // 整段都在画布外（留标签余量）时跳过
        let (min_x, max_x) = (p1.0.min(p2.0), p1.0.max(p2.0));
        let (min_y, max_y) = (p1.1.min(p2.1), p1.1.max(p2.1));
        if max_x < -80.0
            || max_y < -40.0
            || min_x > width as f32 + 80.0
            || min_y > height as f32 + 40.0
        {
            continue;
        }
        let mut pb = tiny_skia::PathBuilder::new();
        pb.move_to(p1.0, p1.1);
        pb.line_to(p2.0, p2.1);
        if let Some(path) = pb.finish() {
            for (w, rgba) in [
                (11.0f32, (45u8, 212u8, 191u8, 100u8)),
                (5.0, (20, 184, 166, 255)),
            ] {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color(tiny_skia::Color::from_rgba8(rgba.0, rgba.1, rgba.2, rgba.3));
                paint.anti_alias = true;
                pixmap.stroke_path(
                    &path,
                    &paint,
                    &tiny_skia::Stroke {
                        width: w,
                        line_cap: tiny_skia::LineCap::Round,
                        ..Default::default()
                    },
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
        }
        for (x, y) in [p1, p2] {
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(x, y, 6.0);
            if let Some(path) = pb.finish() {
                let mut fill = tiny_skia::Paint::default();
                fill.set_color(tiny_skia::Color::from_rgba8(20, 184, 166, 255));
                fill.anti_alias = true;
                pixmap.fill_path(
                    &path,
                    &fill,
                    tiny_skia::FillRule::Winding,
                    tiny_skia::Transform::identity(),
                    None,
                );
                let mut ring = tiny_skia::Paint::default();
                ring.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
                ring.anti_alias = true;
                pixmap.stroke_path(
                    &path,
                    &ring,
                    &tiny_skia::Stroke {
                        width: 2.0,
                        ..Default::default()
                    },
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
        }
        if !seg.label.trim().is_empty() {
            let mid = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
            draw_segment_label(pixmap, mid.0, mid.1 - 16.0, &seg.label, width, height);
        }
    }
}

/// 3x5 小字库单字点阵（每行 3 位，`#`=画点）；不支持的字符返回 `?`。
fn mini_glyph(c: char) -> [&'static str; 5] {
    match c.to_ascii_uppercase() {
        'A' => [".#.", "#.#", "###", "#.#", "#.#"],
        'B' => ["##.", "#.#", "##.", "#.#", "##."],
        'C' => [".##", "#..", "#..", "#..", ".##"],
        'D' => ["##.", "#.#", "#.#", "#.#", "##."],
        'E' => ["###", "#..", "##.", "#..", "###"],
        'F' => ["###", "#..", "##.", "#..", "#.."],
        'G' => [".##", "#..", "#.#", "#.#", ".#."],
        'H' => ["#.#", "#.#", "###", "#.#", "#.#"],
        'I' => ["###", ".#.", ".#.", ".#.", "###"],
        'J' => ["..#", "..#", "..#", "#.#", ".#."],
        'K' => ["#.#", "#.#", "##.", "#.#", "#.#"],
        'L' => ["#..", "#..", "#..", "#..", "###"],
        'M' => ["#.#", "###", "#.#", "#.#", "#.#"],
        'N' => ["#.#", "###", "###", "#.#", "#.#"],
        'O' => [".#.", "#.#", "#.#", "#.#", ".#."],
        'P' => ["##.", "#.#", "##.", "#..", "#.."],
        'Q' => [".#.", "#.#", "#.#", "##.", ".##"],
        'R' => ["##.", "#.#", "##.", "#.#", "#.#"],
        'S' => [".##", "#..", ".#.", "..#", "##."],
        'T' => ["###", ".#.", ".#.", ".#.", ".#."],
        'U' => ["#.#", "#.#", "#.#", "#.#", "###"],
        'V' => ["#.#", "#.#", "#.#", "#.#", ".#."],
        'W' => ["#.#", "#.#", "#.#", "###", "#.#"],
        'X' => ["#.#", "#.#", ".#.", "#.#", "#.#"],
        'Y' => ["#.#", "#.#", ".#.", ".#.", ".#."],
        'Z' => ["###", "..#", ".#.", "#..", "###"],
        '0' => ["###", "#.#", "#.#", "#.#", "###"],
        '1' => [".#.", "##.", ".#.", ".#.", "###"],
        '2' => ["##.", "..#", ".#.", "#..", "###"],
        '3' => ["##.", "..#", ".#.", "..#", "##."],
        '4' => ["#.#", "#.#", "###", "..#", "..#"],
        '5' => ["###", "#..", "##.", "..#", "##."],
        '6' => [".##", "#..", "##.", "#.#", ".#."],
        '7' => ["###", "..#", ".#.", ".#.", ".#."],
        '8' => [".#.", "#.#", ".#.", "#.#", ".#."],
        '9' => [".#.", "#.#", ".##", "..#", "##."],
        '.' => ["...", "...", "...", "...", ".#."],
        '-' => ["...", "...", "###", "...", "..."],
        '/' => ["..#", "..#", ".#.", "#..", "#.."],
        ':' => ["...", ".#.", "...", ".#.", "..."],
        '+' => ["...", ".#.", "###", ".#.", "..."],
        '(' => ["..#", ".#.", ".#.", ".#.", "..#"],
        ')' => ["#..", ".#.", ".#.", ".#.", "#.."],
        ' ' => ["...", "...", "...", "...", "..."],
        _ => ["##.", "..#", ".#.", "...", ".#."],
    }
}

/// 段中点标签：红底白字胶囊（矩形近似），中心对齐 (cx, cy) 并钳制在画布内。
fn draw_segment_label(
    pixmap: &mut tiny_skia::Pixmap,
    cx: f32,
    cy: f32,
    label: &str,
    width: u32,
    height: u32,
) {
    let chars: Vec<char> = label.chars().take(40).collect();
    if chars.is_empty() {
        return;
    }
    // 每字 3 点阵 *2px + 2px 间距，高 5*2=10px，内衬 5/4
    let text_w = chars.len() as f32 * 8.0 - 2.0;
    let (bw, bh) = (text_w + 10.0, 18.0f32);
    let x0 = (cx - bw * 0.5).clamp(2.0, (width as f32 - bw - 2.0).max(2.0));
    let y0 = (cy - bh * 0.5).clamp(2.0, (height as f32 - bh - 2.0).max(2.0));
    let mut pb = tiny_skia::PathBuilder::new();
    if let Some(rect) = tiny_skia::Rect::from_xywh(x0, y0, bw, bh) {
        pb.push_rect(rect);
    }
    if let Some(path) = pb.finish() {
        let mut fill = tiny_skia::Paint::default();
        fill.set_color(tiny_skia::Color::from_rgba8(13, 148, 136, 242));
        fill.anti_alias = true;
        pixmap.fill_path(
            &path,
            &fill,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
        let mut ring = tiny_skia::Paint::default();
        ring.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
        ring.anti_alias = true;
        pixmap.stroke_path(
            &path,
            &ring,
            &tiny_skia::Stroke {
                width: 1.4,
                ..Default::default()
            },
            tiny_skia::Transform::identity(),
            None,
        );
    }
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
    paint.anti_alias = false;
    for (i, c) in chars.iter().enumerate() {
        let gx = x0 + 5.0 + i as f32 * 8.0;
        let gy = y0 + 4.0;
        for (row, line) in mini_glyph(*c).iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                if ch != '#' {
                    continue;
                }
                let mut pb = tiny_skia::PathBuilder::new();
                if let Some(rect) = tiny_skia::Rect::from_xywh(
                    gx + col as f32 * 2.0,
                    gy + row as f32 * 2.0,
                    2.0,
                    2.0,
                ) {
                    pb.push_rect(rect);
                }
                if let Some(path) = pb.finish() {
                    pixmap.fill_path(
                        &path,
                        &paint,
                        tiny_skia::FillRule::Winding,
                        tiny_skia::Transform::identity(),
                        None,
                    );
                }
            }
        }
    }
}

/// 手动描量叠加标记：绿线连顶点、顶点圆点（首点琥珀色示闭合目标），
/// manual_closed 且 ≥3 点时闭合回连 + 半透明绿填充（描面积）。
fn draw_manual_points(
    pixmap: &mut tiny_skia::Pixmap,
    opts: &CadRenderOptions,
    to_s: &dyn Fn(f64, f64) -> (f32, f32),
) {
    let pts: Vec<(f32, f32)> = opts
        .manual_points
        .iter()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .map(|&(x, y)| to_s(x, y))
        .collect();
    if pts.is_empty() {
        return;
    }
    if pts.len() >= 2 {
        let mut pb = tiny_skia::PathBuilder::new();
        pb.move_to(pts[0].0, pts[0].1);
        for &(x, y) in &pts[1..] {
            pb.line_to(x, y);
        }
        if opts.manual_closed {
            pb.close();
        }
        if let Some(path) = pb.finish() {
            if opts.manual_closed && pts.len() >= 3 {
                let mut fill = tiny_skia::Paint::default();
                fill.set_color(tiny_skia::Color::from_rgba8(74, 222, 128, 56));
                fill.anti_alias = true;
                pixmap.fill_path(
                    &path,
                    &fill,
                    tiny_skia::FillRule::Winding,
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
            let mut paint = tiny_skia::Paint::default();
            paint.set_color(tiny_skia::Color::from_rgba8(74, 222, 128, 255));
            paint.anti_alias = true;
            pixmap.stroke_path(
                &path,
                &paint,
                &tiny_skia::Stroke {
                    width: 2.6,
                    ..Default::default()
                },
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
    for (i, &(x, y)) in pts.iter().enumerate() {
        let mut pb = tiny_skia::PathBuilder::new();
        pb.push_circle(x, y, 4.6);
        if let Some(path) = pb.finish() {
            let mut fill = tiny_skia::Paint::default();
            // 首点琥珀色：描面积时点回此处闭合
            fill.set_color(if i == 0 {
                tiny_skia::Color::from_rgba8(251, 191, 36, 255)
            } else {
                tiny_skia::Color::from_rgba8(74, 222, 128, 255)
            });
            fill.anti_alias = true;
            pixmap.fill_path(
                &path,
                &fill,
                tiny_skia::FillRule::Winding,
                tiny_skia::Transform::identity(),
                None,
            );
            let mut ring = tiny_skia::Paint::default();
            ring.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 255));
            ring.anti_alias = true;
            pixmap.stroke_path(
                &path,
                &ring,
                &tiny_skia::Stroke {
                    width: 1.6,
                    ..Default::default()
                },
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
}

/// beta.28 未选中几何/平法标记小点：半径 2.8px 半透明实心圆，
/// 只示意「这里有个候选」，不画编号、不遮图纸（抽稀见
/// [`marker_badge_styles`]）。
fn draw_marker_dot(pixmap: &mut tiny_skia::Pixmap, cx: f32, cy: f32, rgb: (u8, u8, u8)) {
    let mut pb = tiny_skia::PathBuilder::new();
    pb.push_circle(cx, cy, 2.8);
    if let Some(path) = pb.finish() {
        let mut fill = tiny_skia::Paint::default();
        fill.set_color(tiny_skia::Color::from_rgba8(rgb.0, rgb.1, rgb.2, 150));
        fill.anti_alias = true;
        pixmap.fill_path(
            &path,
            &fill,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
    }
}

/// 正常图块小标记：青绿实心圆点 + 白描边，与编号徽章（大圆+数字）区分
fn draw_block_marker(pixmap: &mut tiny_skia::Pixmap, cx: f32, cy: f32) {
    let mut pb = tiny_skia::PathBuilder::new();
    pb.push_circle(cx, cy, 4.0);
    if let Some(path) = pb.finish() {
        let mut fill = tiny_skia::Paint::default();
        fill.set_color(tiny_skia::Color::from_rgba8(45, 212, 191, 255));
        fill.anti_alias = true;
        pixmap.fill_path(
            &path,
            &fill,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
        let mut ring = tiny_skia::Paint::default();
        ring.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, 230));
        ring.anti_alias = true;
        pixmap.stroke_path(
            &path,
            &ring,
            &tiny_skia::Stroke {
                width: 1.2,
                ..Default::default()
            },
            tiny_skia::Transform::identity(),
            None,
        );
    }
}

/// 被排除图块标记：半透明深底 + 灰圈 + 红色 X，一眼看出「这个不计数」
fn draw_excluded_block_marker(pixmap: &mut tiny_skia::Pixmap, cx: f32, cy: f32) {
    let mut pb = tiny_skia::PathBuilder::new();
    pb.push_circle(cx, cy, 11.0);
    if let Some(path) = pb.finish() {
        let mut fill = tiny_skia::Paint::default();
        fill.set_color(tiny_skia::Color::from_rgba8(30, 34, 42, 190));
        fill.anti_alias = true;
        pixmap.fill_path(
            &path,
            &fill,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
        let mut ring = tiny_skia::Paint::default();
        ring.set_color(tiny_skia::Color::from_rgba8(148, 163, 184, 255));
        ring.anti_alias = true;
        pixmap.stroke_path(
            &path,
            &ring,
            &tiny_skia::Stroke {
                width: 2.0,
                ..Default::default()
            },
            tiny_skia::Transform::identity(),
            None,
        );
    }
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(239, 68, 68, 255));
    paint.anti_alias = true;
    let stroke = tiny_skia::Stroke {
        width: 2.6,
        ..Default::default()
    };
    let d = 6.5f32;
    for (p1, p2) in [
        ((cx - d, cy - d), (cx + d, cy + d)),
        ((cx - d, cy + d), (cx + d, cy - d)),
    ] {
        let mut pb = tiny_skia::PathBuilder::new();
        pb.move_to(p1.0, p1.1);
        pb.line_to(p2.0, p2.1);
        if let Some(path) = pb.finish() {
            pixmap.stroke_path(
                &path,
                &paint,
                &stroke,
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
}

/// 编号徽章尺寸（beta.30 B4 固定小尺寸）：高16px胶囊，选中不放大
/// 靠红底+白环区分。返回 (宽, 高)。
pub fn number_badge_size(number: usize) -> (f32, f32) {
    let n = number.to_string().len() as f32;
    ((n * 5.4 + 6.0).max(16.0), 16.0)
}

/// 编号徽章：小胶囊 + 白描边 + 七段数码管式数字
fn draw_number_badge(
    pixmap: &mut tiny_skia::Pixmap,
    cx: f32,
    cy: f32,
    number: usize,
    selected: bool,
    cat_rgb: (u8, u8, u8),
) {
    draw_number_badge_alpha(pixmap, cx, cy, number, selected, cat_rgb, 240)
}

fn draw_number_badge_alpha(
    pixmap: &mut tiny_skia::Pixmap,
    cx: f32,
    cy: f32,
    number: usize,
    selected: bool,
    cat_rgb: (u8, u8, u8),
    alpha: u8,
) {
    let digits: Vec<u8> = number.to_string().bytes().map(|b| b - b'0').collect();
    let dw = 4.2f32;
    let dh = 7.2f32;
    let total_w = dw * digits.len() as f32 + 1.2 * (digits.len().saturating_sub(1)) as f32;
    let (bw, bh) = number_badge_size(number);
    let radius = bh * 0.5;
    // 胶囊底（圆角矩形近似：左右半圆+中段）
    let mut pb = tiny_skia::PathBuilder::new();
    if let Some(rect) = tiny_skia::Rect::from_xywh(cx - bw * 0.5, cy - radius, bw, bh) {
        pb.push_rect(rect);
    }
    if let Some(path) = pb.finish() {
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(if selected {
            tiny_skia::Color::from_rgba8(220, 38, 38, 255)
        } else {
            // 徽章底色=构件类别色（墙橙/柱品红/梁蓝…），与图元着色一致
            tiny_skia::Color::from_rgba8(cat_rgb.0, cat_rgb.1, cat_rgb.2, alpha)
        });
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            tiny_skia::Transform::identity(),
            None,
        );
        let mut ring = tiny_skia::Paint::default();
        ring.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, alpha));
        ring.anti_alias = true;
        pixmap.stroke_path(
            &path,
            &ring,
            &tiny_skia::Stroke {
                width: if selected { 2.0 } else { 1.2 },
                ..Default::default()
            },
            tiny_skia::Transform::identity(),
            None,
        );
    }
    // 数字（七段：a b c d e f g）
    const SEGS: [[bool; 7]; 10] = [
        [true, true, true, true, true, true, false],     // 0
        [false, true, true, false, false, false, false], // 1
        [true, true, false, true, true, false, true],    // 2
        [true, true, true, true, false, false, true],    // 3
        [false, true, true, false, false, true, true],   // 4
        [true, false, true, true, false, true, true],    // 5
        [true, false, true, true, true, true, true],     // 6
        [true, true, true, false, false, false, false],  // 7
        [true, true, true, true, true, true, true],      // 8
        [true, true, true, true, false, true, true],     // 9
    ];
    let scale_d = 1.0f32;
    let (dw, dh) = (dw * scale_d, dh * scale_d);
    let total_w = total_w * scale_d;
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba8(255, 255, 255, alpha));
    paint.anti_alias = true;
    let stroke = tiny_skia::Stroke {
        width: 1.1 * scale_d,
        ..Default::default()
    };
    for (i, d) in digits.iter().enumerate() {
        let x0 = cx - total_w * 0.5 + i as f32 * (dw + 1.2 * scale_d);
        let y0 = cy - dh * 0.5;
        let (xm, ym, x1, y1) = (x0 + dw, y0 + dh * 0.5, x0 + dw, y0 + dh);
        let seg_pts: [((f32, f32), (f32, f32)); 7] = [
            ((x0, y0), (xm, y0)), // a 上
            ((xm, y0), (x1, ym)), // b 右上
            ((x1, ym), (x1, y1)), // c 右下
            ((x0, y1), (xm, y1)), // d 下
            ((x0, ym), (x0, y1)), // e 左下
            ((x0, y0), (x0, ym)), // f 左上
            ((x0, ym), (xm, ym)), // g 中
        ];
        for (on, (p1, p2)) in SEGS[*d as usize].iter().zip(seg_pts.iter()) {
            if !on {
                continue;
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(p1.0, p1.1);
            pb.line_to(p2.0, p2.1);
            if let Some(path) = pb.finish() {
                pixmap.stroke_path(
                    &path,
                    &paint,
                    &stroke,
                    tiny_skia::Transform::identity(),
                    None,
                );
            }
        }
    }
}

// ---------- 单位检测：$INSUNITS / 图幅推断 ----------

/// $INSUNITS 代码 -> (图纸单位->米系数, 单位名)。0=无单位、未知代码返回 None。
/// 代码表为 AutoCAD 标准：1=英寸 2=英尺 4=毫米 5=厘米 6=米 7=千米 10=码 14=分米…
pub fn insunits_scale_to_m(code: i32) -> Option<(f64, &'static str)> {
    Some(match code {
        1 => (0.0254, "inch"),
        2 => (0.3048, "ft"),
        3 => (1609.344, "mile"),
        4 => (0.001, "mm"),
        5 => (0.01, "cm"),
        6 => (1.0, "m"),
        7 => (1000.0, "km"),
        8 => (2.54e-8, "microinch"),
        9 => (2.54e-5, "mil"),
        10 => (0.9144, "yard"),
        11 => (1e-10, "angstrom"),
        12 => (1e-9, "nm"),
        13 => (1e-6, "micron"),
        14 => (0.1, "dm"),
        15 => (10.0, "dam"),
        16 => (100.0, "hm"),
        17 => (1e9, "Gm"),
        18 => (1.495_978_707e11, "AU"),
        19 => (9.4607e15, "ly"),
        20 => (3.0857e16, "pc"),
        21 => (1200.0 / 3937.0, "US ft"),
        22 => (100.0 / 3937.0, "US inch"),
        23 => (3600.0 / 3937.0, "US yard"),
        24 => (6_336_000.0 / 3937.0, "US mile"),
        _ => return None,
    })
}

/// 从 ASCII DXF 文本扫描 HEADER 段的 $INSUNITS（组码 9 后跟 70/值）。
/// 只认 HEADER 段，避免 ENTITIES 里的同名文字误触发；二进制 DXF 返回 None。
pub fn parse_insunits_from_dxf_text(text: &str) -> Option<i32> {
    let lines: Vec<&str> = text.lines().collect();
    let mut section = "";
    let mut i = 0usize;
    while i + 1 < lines.len() {
        let (code, val) = (lines[i].trim(), lines[i + 1].trim());
        if code == "0" && val == "SECTION" {
            if i + 3 < lines.len() && lines[i + 2].trim() == "2" {
                section = lines[i + 3].trim();
                i += 4;
                continue;
            }
        }
        if code == "0" && val == "ENDSEC" {
            section = "";
        }
        if section == "HEADER" && code == "9" && val == "$INSUNITS" {
            let mut j = i + 2;
            while j + 1 < lines.len() {
                let c = lines[j].trim();
                if c == "70" {
                    return lines[j + 1].trim().parse::<i32>().ok();
                }
                if c == "9" || c == "0" {
                    break;
                }
                j += 2;
            }
            return None;
        }
        i += 2;
    }
    None
}

/// 读 DXF 文件头（上限 4MB，HEADER 在文件最前）扫描 $INSUNITS。
fn read_insunits_code(dxf_path: &Path) -> Option<i32> {
    use std::io::Read;
    let file = std::fs::File::open(dxf_path).ok()?;
    let mut buf = Vec::new();
    file.take(4 * 1024 * 1024).read_to_end(&mut buf).ok()?;
    parse_insunits_from_dxf_text(&String::from_utf8_lossy(&buf))
}

/// 按图幅跨度推断单位：建筑平面 mm 图跨度多为数千~数十万，m 图多为数~数百。
/// 跨度 > 500 判 mm，否则判 m。cm 图、小构件详图(mm 跨度<500)、大场地(m 跨度>500)
/// 会误判，故推断结果必须进待确认队列由用户核对（见 uncertain_items）。
pub fn infer_unit_from_span(span: f64) -> (f64, &'static str) {
    if span.is_finite() && span > 500.0 {
        (0.001, "mm")
    } else if span.is_finite() && span > 0.0 {
        (1.0, "m")
    } else {
        (0.001, "mm")
    }
}

/// 单位检测总入口：有 $INSUNITS 且代码有效用之，否则按 bounds 跨度推断。
/// 返回 (scale 图纸单位->米, 单位名, 来源)。
pub fn detect_unit(
    insunits_code: Option<i32>,
    bounds: (f64, f64, f64, f64),
) -> (f64, String, UnitSource) {
    if let Some((scale, label)) = insunits_code.and_then(insunits_scale_to_m) {
        return (scale, label.to_string(), UnitSource::Insunits);
    }
    let span = (bounds.2 - bounds.0).abs().max((bounds.3 - bounds.1).abs());
    let (scale, label) = infer_unit_from_span(span);
    (scale, label.to_string(), UnitSource::Inferred)
}

/// 文档 scale 的安全值：非有限/非正时退回 mm 的 0.001，避免量测出 NaN/0。
fn effective_scale(doc: &CadDocument) -> f64 {
    if doc.scale.is_finite() && doc.scale > 0.0 {
        doc.scale
    } else {
        0.001
    }
}

// ---------- 测量工具（纯函数） ----------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DistanceMeasure {
    /// 图纸原始单位距离
    pub raw: f64,
    /// 换算后米（raw * scale）
    pub meters: f64,
    pub dx_raw: f64,
    pub dy_raw: f64,
}

/// 两点测长：a、b 为图纸世界坐标，scale 为图纸单位->米（通常传 doc.scale）。
pub fn measure_distance(a: (f64, f64), b: (f64, f64), scale: f64) -> DistanceMeasure {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let raw = (dx * dx + dy * dy).sqrt();
    DistanceMeasure {
        raw,
        meters: raw * scale,
        dx_raw: dx,
        dy_raw: dy,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LengthMeasure {
    pub raw: f64,
    pub meters: f64,
    pub segment_count: usize,
}

/// 折线测长：closed=true 时含末点回首点的闭合段。
pub fn measure_polyline_length(pts: &[(f64, f64)], closed: bool, scale: f64) -> LengthMeasure {
    let mut raw = 0.0;
    let mut segment_count = 0usize;
    for w in pts.windows(2) {
        raw += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
        segment_count += 1;
    }
    if closed && pts.len() >= 2 {
        let (f, l) = (pts[0], pts[pts.len() - 1]);
        let gap = ((f.0 - l.0).powi(2) + (f.1 - l.1).powi(2)).sqrt();
        if gap > 1e-9 {
            raw += gap;
            segment_count += 1;
        }
    }
    LengthMeasure {
        raw,
        meters: raw * scale,
        segment_count,
    }
}

/// 点到线段距离（图纸原始单位）。
pub fn point_segment_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 <= 1e-18 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    };
    let (cx, cy) = (a.0 + t * dx, a.1 + t * dy);
    ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt()
}

/// 点在多边形环内判定（射线法，边界上算在内）。pts 为环顶点（首尾可重复）。
pub fn point_in_polygon(p: (f64, f64), pts: &[(f64, f64)]) -> bool {
    if pts.len() < 3 || !p.0.is_finite() || !p.1.is_finite() {
        return false;
    }
    let n = pts.len();
    for i in 0..n {
        if point_segment_distance(p, pts[i], pts[(i + 1) % n]) <= 1e-7 {
            return true;
        }
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        if (yi > p.1) != (yj > p.1) {
            let x_cross = xi + (p.1 - yi) * (xj - xi) / (yj - yi);
            if p.0 < x_cross {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// 点选闭合面积结果：与闭合环编号体系对应（number/layer/region_index）。
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedAreaMeasure {
    /// 全局编号（#n）；图元与闭合环列表对不上时为 None
    pub number: Option<usize>,
    pub layer: String,
    pub region_index: usize,
    pub category: ComponentCategory,
    pub area_raw: f64,
    pub perimeter_raw: f64,
    /// 按 doc.scale 换算
    pub area_m2: f64,
    pub perimeter_m: f64,
    pub center: (f64, f64),
    pub bounds: (f64, f64, f64, f64),
}

/// 点选闭合面积：找真正包含点击点的闭合环（多边形用 point_in_polygon，
/// 圆用半径判定；只看可见图层），嵌套时取面积最小者（内环优先）。
/// 与 nearest_closed_region 的区别：后者按包围盒就近拾取，本函数要求点在环内。
pub fn measure_closed_area_at(doc: &CadDocument, wx: f64, wy: f64) -> Option<ClosedAreaMeasure> {
    if !wx.is_finite() || !wy.is_finite() {
        return None;
    }
    let scale = effective_scale(doc);
    // 按导入顺序给每层闭合图元编号，与 closed_regions 顺序一致
    // （闭合多段线面积>1e-6 才入列、圆恒入列，与 load_cad_file 一致）
    let mut counter: BTreeMap<String, usize> = BTreeMap::new();
    let mut best: Option<ClosedAreaMeasure> = None;
    let consider = |layer: &str,
                    region_index: usize,
                    area_raw: f64,
                    perimeter_raw: f64,
                    center: (f64, f64),
                    bounds: (f64, f64, f64, f64),
                    best: &mut Option<ClosedAreaMeasure>| {
        let better = match best {
            None => true,
            Some(b) => {
                area_raw < b.area_raw - 1e-9
                    || ((area_raw - b.area_raw).abs() <= 1e-9 && perimeter_raw < b.perimeter_raw)
            }
        };
        if better {
            // 中心/范围优先用已存闭合环的（与徽章一致），对不上时用现算值
            let stored = doc
                .layers
                .get(layer)
                .and_then(|s| s.closed_regions.get(region_index));
            *best = Some(ClosedAreaMeasure {
                number: region_global_number(doc, layer, region_index),
                layer: layer.to_string(),
                region_index,
                category: classify_layer_category(layer),
                area_raw,
                perimeter_raw,
                area_m2: area_raw * scale * scale,
                perimeter_m: perimeter_raw * scale,
                center: stored.map(|r| r.center).unwrap_or(center),
                bounds: stored.map(|r| r.bounds).unwrap_or(bounds),
            });
        }
    };
    for prim in &doc.primitives {
        match prim {
            CadPrimitive::Polyline {
                layer,
                pts,
                closed: true,
                ..
            } if pts.len() >= 3 => {
                let (peri, area) = calc_poly_metrics(pts, true);
                if area <= 1e-6 {
                    continue;
                }
                let idx = {
                    let e = counter.entry(layer.clone()).or_insert(0);
                    let v = *e;
                    *e += 1;
                    v
                };
                if !doc.layers.get(layer).map(|l| l.visible).unwrap_or(true) {
                    continue;
                }
                if point_in_polygon((wx, wy), pts) {
                    consider(
                        layer,
                        idx,
                        area,
                        peri,
                        polygon_centroid(pts),
                        points_bounds(pts),
                        &mut best,
                    );
                }
            }
            CadPrimitive::Circle {
                layer, cx, cy, r, ..
            } => {
                let idx = {
                    let e = counter.entry(layer.clone()).or_insert(0);
                    let v = *e;
                    *e += 1;
                    v
                };
                if !doc.layers.get(layer).map(|l| l.visible).unwrap_or(true) {
                    continue;
                }
                if ((wx - cx).powi(2) + (wy - cy).powi(2)).sqrt() <= *r {
                    consider(
                        layer,
                        idx,
                        std::f64::consts::PI * r * r,
                        2.0 * std::f64::consts::PI * r,
                        (*cx, *cy),
                        (cx - r, cy - r, cx + r, cy + r),
                        &mut best,
                    );
                }
            }
            _ => {}
        }
    }
    best
}

/// 图块实例引用（带稳定索引，排除/高亮用）。
#[derive(Debug, Clone, PartialEq)]
pub struct BlockInstanceRef {
    pub index: usize,
    pub layer: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
}

/// 全部图块实例（旧工程文件无实例数据时为空，计数退回 block_counts 汇总）。
pub fn block_instance_refs(doc: &CadDocument) -> Vec<BlockInstanceRef> {
    doc.block_instances
        .iter()
        .enumerate()
        .map(|(index, b)| BlockInstanceRef {
            index,
            layer: b.layer.clone(),
            name: b.name.clone(),
            x: b.x,
            y: b.y,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockCount {
    pub layer: String,
    pub name: String,
    /// 该图块总实例数
    pub total: usize,
    /// 被排除数
    pub excluded: usize,
    /// 有效计数 = total - excluded
    pub count: usize,
}

/// 图块计数（按图层+块名分组，排序稳定），excluded 为要排除的实例索引集合
/// （索引见 block_instance_refs）。无实例数据的旧文档退回 block_counts 汇总，
/// 此时 excluded 恒为 0（无法按索引/位置排除）。
pub fn count_blocks(doc: &CadDocument, excluded: &HashSet<usize>) -> Vec<BlockCount> {
    let mut map: BTreeMap<(String, String), BlockCount> = BTreeMap::new();
    if doc.block_instances.is_empty() {
        for (lname, stat) in &doc.layers {
            for (name, &n) in &stat.block_counts {
                map.insert(
                    (lname.clone(), name.clone()),
                    BlockCount {
                        layer: lname.clone(),
                        name: name.clone(),
                        total: n,
                        excluded: 0,
                        count: n,
                    },
                );
            }
        }
        return map.into_values().collect();
    }
    for (i, b) in doc.block_instances.iter().enumerate() {
        let e = map
            .entry((b.layer.clone(), b.name.clone()))
            .or_insert_with(|| BlockCount {
                layer: b.layer.clone(),
                name: b.name.clone(),
                total: 0,
                excluded: 0,
                count: 0,
            });
        e.total += 1;
        if excluded.contains(&i) {
            e.excluded += 1;
        } else {
            e.count += 1;
        }
    }
    map.into_values().collect()
}

/// 图块计数（按位置排除）：实例位置落在任一排除点 tol_raw（图纸单位）内即排除。
pub fn count_blocks_excluding_positions(
    doc: &CadDocument,
    excluded_positions: &[(f64, f64)],
    tol_raw: f64,
) -> Vec<BlockCount> {
    let tol = tol_raw.max(0.0);
    let excluded: HashSet<usize> = doc
        .block_instances
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            excluded_positions
                .iter()
                .any(|&(x, y)| ((b.x - x).powi(2) + (b.y - y).powi(2)).sqrt() <= tol)
        })
        .map(|(i, _)| i)
        .collect();
    count_blocks(doc, &excluded)
}

/// 点击点 tol_raw 内的图块实例索引（按距离升序），供「点选排除」交互用。
pub fn block_indices_near(doc: &CadDocument, wx: f64, wy: f64, tol_raw: f64) -> Vec<usize> {
    let tol = tol_raw.max(0.0);
    let mut hits: Vec<(f64, usize)> = doc
        .block_instances
        .iter()
        .enumerate()
        .map(|(i, b)| (((b.x - wx).powi(2) + (b.y - wy).powi(2)).sqrt(), i))
        .filter(|(d, _)| *d <= tol)
        .collect();
    hits.sort_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.cmp(&b.1))
    });
    hits.into_iter().map(|(_, i)| i).collect()
}

/// 吸附类型：端点 / 圆心 / 交点（线段-线段、线段-圆/弧、圆-圆/圆-弧/弧-弧，见 snap_point）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapKind {
    Endpoint,
    Center,
    Intersection,
}
impl SnapKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Endpoint => "端点",
            Self::Center => "圆心",
            Self::Intersection => "交点",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapPoint {
    pub x: f64,
    pub y: f64,
    pub kind: SnapKind,
    pub layer: String,
    /// 与查询点的距离（图纸原始单位）
    pub dist_raw: f64,
}

/// 交点吸附候选线段（粗筛后保留）：prim/seg 标识来源图元与段序，
/// 同一多段线相邻段在公共顶点处的「交点」即端点本身，求交时跳过。
struct SegCand<'a> {
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    layer: &'a str,
    prim: usize,
    seg: usize,
    prim_segs: usize,
    closed: bool,
    /// 查询点到线段的距离（粗筛与候选截断排序用）
    dist: f64,
}

/// 交点吸附候选圆/弧：arc 为 Some((起始角°, 扫掠角°)) 时交点还须落在弧段上。
struct CircCand<'a> {
    cx: f64,
    cy: f64,
    r: f64,
    layer: &'a str,
    arc: Option<(f64, f64)>,
    /// |查询点到圆心距离 - 半径|（粗筛与截断排序用）
    gap: f64,
}

/// 点到线段距离
fn point_seg_dist(px: f64, py: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    let (dx, dy) = (x2 - x1, y2 - y1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 <= 1e-18 {
        0.0
    } else {
        (((px - x1) * dx + (py - y1) * dy) / len2).clamp(0.0, 1.0)
    };
    let (qx, qy) = (x1 + t * dx, y1 + t * dy);
    ((px - qx).powi(2) + (py - qy).powi(2)).sqrt()
}

/// 线段-线段交点：平行/共线（含重叠段，无单点交点）返回 None，
/// 其端点本身已是端点吸附候选。
fn seg_seg_intersection(a: &SegCand, b: &SegCand) -> Option<(f64, f64)> {
    let (d1x, d1y) = (a.x2 - a.x1, a.y2 - a.y1);
    let (d2x, d2y) = (b.x2 - b.x1, b.y2 - b.y1);
    let denom = d1x * d2y - d1y * d2x;
    let scale = (d1x * d1x + d1y * d1y).sqrt() * (d2x * d2x + d2y * d2y).sqrt();
    if scale <= 1e-18 || denom.abs() <= 1e-12 * scale {
        return None;
    }
    let (ex, ey) = (b.x1 - a.x1, b.y1 - a.y1);
    let t = (ex * d2y - ey * d2x) / denom;
    let u = (ex * d1y - ey * d1x) / denom;
    const EPS: f64 = 1e-9;
    if t < -EPS || t > 1.0 + EPS || u < -EPS || u > 1.0 + EPS {
        return None;
    }
    let t = t.clamp(0.0, 1.0);
    Some((a.x1 + t * d1x, a.y1 + t * d1y))
}

/// 点是否落在弧段角度范围内（start_deg 起逆时针扫掠 sweep_deg）
fn angle_in_arc(x: f64, y: f64, cx: f64, cy: f64, start_deg: f64, sweep_deg: f64) -> bool {
    if sweep_deg >= 360.0 - 1e-9 {
        return true;
    }
    let ang = (y - cy).atan2(x - cx).to_degrees();
    let rel = (ang - start_deg).rem_euclid(360.0);
    rel <= sweep_deg + 1e-7 || rel >= 360.0 - 1e-7
}

/// 线段-圆/弧交点（0/1/2 个，相切为 1 个；弧还要过角度范围）
fn seg_circle_intersections(s: &SegCand, c: &CircCand) -> [Option<(f64, f64)>; 2] {
    let mut out = [None, None];
    let (dx, dy) = (s.x2 - s.x1, s.y2 - s.y1);
    let (fx, fy) = (s.x1 - c.cx, s.y1 - c.cy);
    let a = dx * dx + dy * dy;
    if a <= 1e-18 || c.r <= 0.0 {
        return out;
    }
    let b = 2.0 * (fx * dx + fy * dy);
    let cc = fx * fx + fy * fy - c.r * c.r;
    let disc = b * b - 4.0 * a * cc;
    if disc < -1e-9 * (b * b + 1.0) {
        return out;
    }
    let sq = disc.max(0.0).sqrt();
    for (i, t) in [(-b - sq) / (2.0 * a), (-b + sq) / (2.0 * a)]
        .into_iter()
        .enumerate()
    {
        if i == 1 && sq <= 1e-12 {
            break;
        } // 相切只报一次
        if t < -1e-9 || t > 1.0 + 1e-9 {
            continue;
        }
        let t = t.clamp(0.0, 1.0);
        let (x, y) = (s.x1 + t * dx, s.y1 + t * dy);
        if let Some((start, sweep)) = c.arc {
            if !angle_in_arc(x, y, c.cx, c.cy, start, sweep) {
                continue;
            }
        }
        out[i] = Some((x, y));
    }
    out
}

/// 圆-圆 / 圆-弧 / 弧-弧交点（0/1/2 个，相切为 1 个；弧还要过角度范围）。
/// 同心（含重合圆，无单点交点）、相离、内含无交点返回空。
fn circle_circle_intersections(a: &CircCand, b: &CircCand) -> [Option<(f64, f64)>; 2] {
    let mut out = [None, None];
    if a.r <= 0.0 || b.r <= 0.0 {
        return out;
    }
    let (dx, dy) = (b.cx - a.cx, b.cy - a.cy);
    let d2 = dx * dx + dy * dy;
    let d = d2.sqrt();
    // 同心：重合圆交点无穷、不同半径无交点，都不报单点交点
    if d <= 1e-12 {
        return out;
    }
    if d > a.r + b.r + 1e-9 || d < (a.r - b.r).abs() - 1e-9 {
        return out;
    }
    // 交点连线中点到 a 圆心沿圆心连线方向的距离
    let along = (a.r * a.r - b.r * b.r + d2) / (2.0 * d);
    let h2 = a.r * a.r - along * along;
    if h2 < -1e-9 * (a.r * a.r).max(1.0) {
        return out;
    }
    let h = h2.max(0.0).sqrt();
    let (ux, uy) = (dx / d, dy / d);
    let (mx, my) = (a.cx + along * ux, a.cy + along * uy);
    for (i, sign) in [1.0f64, -1.0].into_iter().enumerate() {
        if i == 1 && h <= 1e-12 {
            break;
        } // 相切只报一次
        let (x, y) = (mx - sign * h * uy, my + sign * h * ux);
        if let Some((start, sweep)) = a.arc {
            if !angle_in_arc(x, y, a.cx, a.cy, start, sweep) {
                continue;
            }
        }
        if let Some((start, sweep)) = b.arc {
            if !angle_in_arc(x, y, b.cx, b.cy, start, sweep) {
                continue;
            }
        }
        out[i] = Some((x, y));
    }
    out
}

/// 线段入交点候选：先包围盒粗筛（段 bbox 外扩 tol 须含查询点），
/// 再点-段距离粗筛（容差内交点必在段上，段到查询点距离必 <= tol）。
#[allow(clippy::too_many_arguments)]
fn push_seg_cand<'a>(
    segs: &mut Vec<SegCand<'a>>,
    wx: f64,
    wy: f64,
    tol_raw: f64,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    layer: &'a str,
    prim: usize,
    seg: usize,
    prim_segs: usize,
    closed: bool,
) {
    if wx < x1.min(x2) - tol_raw
        || wx > x1.max(x2) + tol_raw
        || wy < y1.min(y2) - tol_raw
        || wy > y1.max(y2) + tol_raw
    {
        return;
    }
    let dist = point_seg_dist(wx, wy, x1, y1, x2, y2);
    if dist <= tol_raw {
        segs.push(SegCand {
            x1,
            y1,
            x2,
            y2,
            layer,
            prim,
            seg,
            prim_segs,
            closed,
            dist,
        });
    }
}

/// 交点来源图层标注：同层只写一层，跨层写「层A×层B」，便于追溯交点由哪两部分构成
fn join_snap_layers(a: &str, b: &str) -> String {
    if a == b {
        a.to_string()
    } else {
        format!("{a}×{b}")
    }
}

/// 吸附：给定世界坐标，在 tol_raw（图纸单位）内返回最近的端点/圆心/交点。
/// 候选：直线两端、多段线全部顶点、圆/弧圆心、弧两端（端点/圆心）；
/// 线段-线段交点（Line 与 Polyline 各段，含闭合多段线闭合段）、
/// 线段-圆/弧交点、圆-圆/圆-弧/弧-弧交点（弧交点须落在弧段角度内）；只看可见图层。
/// 排序：距离优先（最近者胜）；同距时端点 > 交点 > 圆心
/// （T 形交点恰在某端点上时报端点，来源更明确）。
/// 交点性能：先粗筛——只有「到查询点距离 <= tol」的线段、以及
/// 「|到圆心距离-半径| <= tol」的圆/弧才可能含容差内交点（O(n) 单扫，
/// 与端点扫描同阶）；再只在粗筛候选间两两求交，避免大图 O(n²) 全扫。
/// 极端密集（大容差+填充线）时按到查询点距离截断到最近 256 段 / 64 圆，
/// 交点只在这批最近候选里找。
pub fn snap_point(doc: &CadDocument, wx: f64, wy: f64, tol_raw: f64) -> Option<SnapPoint> {
    if !wx.is_finite() || !wy.is_finite() || !tol_raw.is_finite() || tol_raw < 0.0 {
        return None;
    }
    let priority = |k: SnapKind| match k {
        SnapKind::Endpoint => 0,
        SnapKind::Intersection => 1,
        SnapKind::Center => 2,
    };
    let mut best: Option<SnapPoint> = None;
    let consider = |x: f64, y: f64, kind: SnapKind, layer: &str, best: &mut Option<SnapPoint>| {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let dist = ((x - wx).powi(2) + (y - wy).powi(2)).sqrt();
        if dist > tol_raw {
            return;
        }
        let better = match best {
            None => true,
            Some(b) => {
                dist < b.dist_raw - 1e-9
                    || ((dist - b.dist_raw).abs() <= 1e-9 && priority(kind) < priority(b.kind))
            }
        };
        if better {
            *best = Some(SnapPoint {
                x,
                y,
                kind,
                layer: layer.to_string(),
                dist_raw: dist,
            });
        }
    };
    let mut segs: Vec<SegCand> = Vec::new();
    let mut circs: Vec<CircCand> = Vec::new();
    for (prim_idx, prim) in doc.primitives.iter().enumerate() {
        let layer = match prim {
            CadPrimitive::Line { layer, .. }
            | CadPrimitive::Polyline { layer, .. }
            | CadPrimitive::Circle { layer, .. }
            | CadPrimitive::Arc { layer, .. } => layer.as_str(),
        };
        if !doc.layers.get(layer).map(|l| l.visible).unwrap_or(true) {
            continue;
        }
        match prim {
            CadPrimitive::Line { x1, y1, x2, y2, .. } => {
                consider(*x1, *y1, SnapKind::Endpoint, layer, &mut best);
                consider(*x2, *y2, SnapKind::Endpoint, layer, &mut best);
                push_seg_cand(
                    &mut segs, wx, wy, tol_raw, *x1, *y1, *x2, *y2, layer, prim_idx, 0, 1, false,
                );
            }
            CadPrimitive::Polyline { pts, closed, .. } => {
                for &(x, y) in pts {
                    consider(x, y, SnapKind::Endpoint, layer, &mut best);
                }
                let n = pts.len();
                let prim_segs = if *closed && n >= 3 {
                    n
                } else {
                    n.saturating_sub(1)
                };
                for i in 0..prim_segs {
                    let (x1, y1) = pts[i];
                    let (x2, y2) = pts[(i + 1) % n];
                    if (x2 - x1).abs() <= 1e-12 && (y2 - y1).abs() <= 1e-12 {
                        continue;
                    }
                    push_seg_cand(
                        &mut segs, wx, wy, tol_raw, x1, y1, x2, y2, layer, prim_idx, i, prim_segs,
                        *closed,
                    );
                }
            }
            CadPrimitive::Circle { cx, cy, r, .. } => {
                consider(*cx, *cy, SnapKind::Center, layer, &mut best);
                let gap = (((wx - cx).powi(2) + (wy - cy).powi(2)).sqrt() - r).abs();
                if gap <= tol_raw {
                    circs.push(CircCand {
                        cx: *cx,
                        cy: *cy,
                        r: *r,
                        layer,
                        arc: None,
                        gap,
                    });
                }
            }
            CadPrimitive::Arc {
                cx,
                cy,
                r,
                start_deg,
                end_deg,
                ..
            } => {
                consider(*cx, *cy, SnapKind::Center, layer, &mut best);
                for deg in [*start_deg, *end_deg] {
                    let rad = deg.to_radians();
                    consider(
                        cx + r * rad.cos(),
                        cy + r * rad.sin(),
                        SnapKind::Endpoint,
                        layer,
                        &mut best,
                    );
                }
                let gap = (((wx - cx).powi(2) + (wy - cy).powi(2)).sqrt() - r).abs();
                if gap <= tol_raw {
                    let mut sweep = (end_deg - start_deg).rem_euclid(360.0);
                    if sweep <= 0.0 {
                        sweep = 360.0;
                    }
                    circs.push(CircCand {
                        cx: *cx,
                        cy: *cy,
                        r: *r,
                        layer,
                        arc: Some((*start_deg, sweep)),
                        gap,
                    });
                }
            }
        }
    }
    // 密集截断：只保留离查询点最近的候选，两两求交规模有界（256²/2≈3.3 万次）
    const MAX_SEG_CANDS: usize = 256;
    const MAX_CIRC_CANDS: usize = 64;
    if segs.len() > MAX_SEG_CANDS {
        segs.sort_by(|a, b| {
            a.dist
                .partial_cmp(&b.dist)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        segs.truncate(MAX_SEG_CANDS);
    }
    if circs.len() > MAX_CIRC_CANDS {
        circs.sort_by(|a, b| {
            a.gap
                .partial_cmp(&b.gap)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        circs.truncate(MAX_CIRC_CANDS);
    }
    // 线段-线段交点（同图元相邻段跳过：公共顶点已是端点候选）
    for i in 0..segs.len() {
        for j in (i + 1)..segs.len() {
            let (a, b) = (&segs[i], &segs[j]);
            if a.prim == b.prim {
                let wrap = a.closed
                    && a.prim_segs >= 3
                    && ((a.seg == 0 && b.seg == a.prim_segs - 1)
                        || (b.seg == 0 && a.seg == a.prim_segs - 1));
                if a.seg.abs_diff(b.seg) == 1 || wrap {
                    continue;
                }
            }
            if let Some((x, y)) = seg_seg_intersection(a, b) {
                let layer = join_snap_layers(a.layer, b.layer);
                consider(x, y, SnapKind::Intersection, &layer, &mut best);
            }
        }
    }
    // 线段-圆/弧交点
    for s in &segs {
        for c in &circs {
            for pt in seg_circle_intersections(s, c).into_iter().flatten() {
                let layer = join_snap_layers(s.layer, c.layer);
                consider(pt.0, pt.1, SnapKind::Intersection, &layer, &mut best);
            }
        }
    }
    // 圆-圆 / 圆-弧 / 弧-弧交点：候选圆已按 gap<=tol 粗筛并截断到 64 个，
    // 两两求交至多约 2000 次；容差内交点必使两圆 gap<=tol，不会漏筛。
    for i in 0..circs.len() {
        for j in (i + 1)..circs.len() {
            let (a, b) = (&circs[i], &circs[j]);
            for pt in circle_circle_intersections(a, b).into_iter().flatten() {
                let layer = join_snap_layers(a.layer, b.layer);
                consider(pt.0, pt.1, SnapKind::Intersection, &layer, &mut best);
            }
        }
    }
    best
}

// ---------- 待确认队列 ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncertainKind {
    /// 单位为推断，未经 $INSUNITS/手动确认
    UnitInferred,
    /// 未识别出任何几何图元
    NoGeometry,
    /// 含不支持实体，可能漏量
    UnsupportedEntities,
    /// 含代理/自定义对象（天正等），须 LCZH 转 T3 后重导
    ProxyObjects,
    /// 近闭合但未闭合的多段线（首尾间隙 <= 1cm），面积未计入
    UnclosedRing,
    /// 被判非计量图层却含闭合环/图块，可能误排除
    NonQuantifiableWithGeometry,
    /// 可计量图层未能分类（类别=其他），低置信
    UnclassifiedLayer,
    /// 极小闭合环（面积 < 0.001 m²），疑似碎片/填充
    TinyClosedRegion,
    /// 有图块计数但无实例位置（旧文件），不可按位置排除
    BlockInstancesMissing,
}
impl UncertainKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::UnitInferred => "单位待确认",
            Self::NoGeometry => "无几何",
            Self::UnsupportedEntities => "不支持实体",
            Self::ProxyObjects => "代理/自定义对象",
            Self::UnclosedRing => "未闭合",
            Self::NonQuantifiableWithGeometry => "非计量层含几何",
            Self::UnclassifiedLayer => "未分类图层",
            Self::TinyClosedRegion => "极小闭合环",
            Self::BlockInstancesMissing => "图块无位置",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncertainSeverity {
    Warning,
    Info,
}

/// 一条待确认项。center/bounds 有值时界面可点击定位到图纸相应位置。
#[derive(Debug, Clone, PartialEq)]
pub struct UncertainItem {
    pub kind: UncertainKind,
    pub severity: UncertainSeverity,
    pub layer: Option<String>,
    pub message: String,
    /// 涉及数量（图元/环/实体个数；单位类为 1）
    pub count: usize,
    pub center: Option<(f64, f64)>,
    pub bounds: Option<(f64, f64, f64, f64)>,
}

/// 待确认队列：汇总低置信/未分类/未闭合等需人工核对的提示，按重要性排序
/// （单位 > 无几何/不支持实体 > 未闭合 > 非计量含几何 > 未分类 > 极小环 > 图块无位置），
/// 同类按图层名序。每层同类问题聚合为一条，避免刷屏。
pub fn uncertain_items(doc: &CadDocument) -> Vec<UncertainItem> {
    use UncertainKind::*;
    use UncertainSeverity::*;
    let scale = effective_scale(doc);
    let mut out: Vec<UncertainItem> = Vec::new();
    let mut push = |kind,
                    severity,
                    layer: Option<String>,
                    message: String,
                    count: usize,
                    center: Option<(f64, f64)>,
                    bounds: Option<(f64, f64, f64, f64)>| {
        out.push(UncertainItem {
            kind,
            severity,
            layer,
            message,
            count,
            center,
            bounds,
        });
    };

    if doc.unit_source == UnitSource::Inferred {
        push(
            UnitInferred,
            Warning,
            None,
            format!(
                "单位为按图幅推断（{}，scale={}），请确认后再算量",
                doc.unit_label, doc.scale
            ),
            1,
            None,
            None,
        );
    }
    if doc.primitives.is_empty() {
        push(
            NoGeometry,
            Warning,
            None,
            "未识别出几何图元，若含天正代理实体请转 T3 后重新导入".into(),
            doc.raw_entity_count,
            None,
            None,
        );
    }
    if doc.diagnostics.unsupported_count > 0 {
        push(
            UnsupportedEntities,
            Warning,
            None,
            format!(
                "{} 个实体不支持解析（曲面等），可能漏量",
                doc.diagnostics.unsupported_count
            ),
            doc.diagnostics.unsupported_count,
            None,
            None,
        );
    }
    let proxy = doc.proxy_detection();
    if let Some(warning) = &proxy.warning {
        push(
            ProxyObjects,
            Warning,
            None,
            warning.clone(),
            proxy.total_proxy_count().max(1),
            None,
            None,
        );
    }

    // 未闭合：首尾间隙 <= 1cm 的开放多段线，疑似漏闭合的环（面积未计入）
    let gap_tol_raw = 0.01 / scale;
    let mut unclosed: BTreeMap<String, (usize, f64, (f64, f64), (f64, f64, f64, f64))> =
        BTreeMap::new();
    for prim in &doc.primitives {
        if let CadPrimitive::Polyline {
            layer,
            pts,
            closed: false,
            ..
        } = prim
        {
            if pts.len() < 3 {
                continue;
            }
            let (f, l) = (pts[0], pts[pts.len() - 1]);
            let gap = ((f.0 - l.0).powi(2) + (f.1 - l.1).powi(2)).sqrt();
            if gap <= gap_tol_raw {
                let e = unclosed
                    .entry(layer.clone())
                    .or_insert_with(|| (0, gap, polygon_centroid(pts), points_bounds(pts)));
                e.0 += 1;
                e.1 = e.1.min(gap);
            }
        }
    }
    for (layer, (count, min_gap, center, bounds)) in unclosed {
        push(
            UnclosedRing,
            Warning,
            Some(layer.clone()),
            format!(
                "图层「{layer}」有 {count} 条近闭合多段线未闭合（最小首尾间隙 {:.1}mm），其面积未计入",
                min_gap * scale * 1000.0
            ),
            count,
            Some(center),
            Some(bounds),
        );
    }

    for (lname, stat) in &doc.layers {
        let block_total: usize = stat.block_counts.values().sum();
        if stat.semantic == LayerSemantic::NonQuantifiable
            && (!stat.closed_regions.is_empty() || block_total > 0)
        {
            let count = stat.closed_regions.len() + block_total;
            push(
                NonQuantifiableWithGeometry,
                Warning,
                Some(lname.clone()),
                format!(
                    "图层「{lname}」被判为非计量（标注/文字），但含 {} 个闭合环、{block_total} 个图块，已排除算量，请确认",
                    stat.closed_regions.len()
                ),
                count,
                stat.closed_regions.first().map(|r| r.center),
                stat.closed_regions.first().map(|r| r.bounds),
            );
        }
    }
    for (lname, stat) in &doc.layers {
        if stat.semantic == LayerSemantic::Quantifiable
            && classify_layer_category(lname) == ComponentCategory::Other
            && stat.entity_count > 0
        {
            push(
                UnclassifiedLayer,
                Info,
                Some(lname.clone()),
                format!(
                    "图层「{lname}」未能识别构件类别（{} 个实体），按「其他」统计，请确认归类",
                    stat.entity_count
                ),
                stat.entity_count,
                layer_bounds(doc, lname).map(|b| ((b.0 + b.2) * 0.5, (b.1 + b.3) * 0.5)),
                layer_bounds(doc, lname),
            );
        }
    }
    for (lname, stat) in &doc.layers {
        let tiny: Vec<&ClosedRegionItem> = stat
            .closed_regions
            .iter()
            .filter(|r| r.area_raw > 0.0 && r.area_raw * scale * scale < 0.001)
            .collect();
        if !tiny.is_empty() {
            push(
                TinyClosedRegion,
                Info,
                Some(lname.clone()),
                format!(
                    "图层「{lname}」有 {} 个极小闭合环（面积 < 0.001m²），疑似碎片/填充，请确认是否计入",
                    tiny.len()
                ),
                tiny.len(),
                Some(tiny[0].center),
                Some(tiny[0].bounds),
            );
        }
    }
    let block_total: usize = doc
        .layers
        .values()
        .flat_map(|s| s.block_counts.values())
        .sum();
    if doc.block_instances.is_empty() && block_total > 0 {
        push(
            BlockInstancesMissing,
            Info,
            None,
            format!(
                "{block_total} 个图块只有计数、无实例位置（旧工程文件），不可按位置排除；重新导入图纸可补齐"
            ),
            block_total,
            None,
            None,
        );
    }
    out
}

/// 按构件类别汇总量测（生成构件计算式用）：只统计可计量图层，
/// 轴线/标注不参与。scale 为图纸单位->米换算（mm 图纸 0.001）。
#[derive(Debug, Clone, Default)]
pub struct CategorySummary {
    pub category: ComponentCategory,
    pub layers: Vec<String>,
    pub total_length_m: f64,
    pub closed_area_m2: f64,
    pub closed_perimeter_m: f64,
    pub region_count: usize,
    pub block_count: usize,
}
impl Default for ComponentCategory {
    fn default() -> Self {
        Self::Other
    }
}
pub fn category_summaries(doc: &CadDocument, scale: f64) -> Vec<CategorySummary> {
    let mut map: BTreeMap<ComponentCategory, CategorySummary> = BTreeMap::new();
    for (lname, stat) in &doc.layers {
        if stat.semantic != LayerSemantic::Quantifiable {
            continue;
        }
        let cat = classify_layer_category(lname);
        if matches!(cat, ComponentCategory::Axis | ComponentCategory::Annotation) {
            continue;
        }
        let e = map.entry(cat).or_insert_with(|| CategorySummary {
            category: cat,
            ..Default::default()
        });
        e.layers.push(lname.clone());
        e.total_length_m += stat.total_length_raw * scale;
        e.region_count += stat.closed_regions.len();
        e.block_count += stat.block_counts.values().sum::<usize>();
        for r in &stat.closed_regions {
            e.closed_area_m2 += r.area_raw * scale * scale;
            e.closed_perimeter_m += r.perimeter_raw * scale;
        }
    }
    map.into_values()
        .filter(|c| {
            c.total_length_m > 1e-6
                || c.closed_area_m2 > 1e-6
                || c.region_count > 0
                || c.block_count > 0
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_paths_from_registry_text() {
        let text = "    AcadLocation    REG_SZ    D:\\Program Files\\Autodesk\\AutoCAD 2024\\acad.exe\r\n    中文路径 REG_SZ E:\\天正\\Tangent\\accoreconsole.exe\r\n";
        let found = extract_exe_paths(text, &["acad.exe", "accoreconsole.exe"]);
        assert!(
            found
                .iter()
                .any(|p| p.to_string_lossy().contains("AutoCAD 2024")),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .any(|p| p.to_string_lossy().contains("accoreconsole")),
            "{found:?}"
        );
    }

    #[test]
    fn dwg_convert_failure_returns_log() {
        // Linux 上没有 AutoCAD/ODA，应返回带尝试日志的错误而非吞错
        let fake = std::env::temp_dir().join("gcsp_fake_test.dwg");
        std::fs::write(&fake, b"not a dwg").unwrap();
        let err = convert_dwg_to_temp_dxf(&fake).expect_err("should fail without converters");
        assert!(err.contains("未能自动转换"), "{err}");
        assert!(err.contains("GCSP_ACAD_PATH"), "{err}");
    }

    #[test]
    fn robust_bounds_crops_far_outlier() {
        // 主体在 0..9000，另有一个远在 1e6 的离群点：主体范围不应被撑大
        let mut prims = Vec::new();
        for i in 0..40 {
            let x = (i % 10) as f64 * 1000.0;
            let y = (i / 10) as f64 * 1000.0;
            prims.push(CadPrimitive::Line {
                layer: "W".into(),
                x1: x,
                y1: y,
                x2: x + 500.0,
                y2: y + 500.0,
                color_idx: 7,
                block_instance: None,
            });
        }
        prims.push(CadPrimitive::Line {
            layer: "X".into(),
            x1: 1e6,
            y1: 1e6,
            x2: 1e6 + 10.0,
            y2: 1e6,
            color_idx: 7,
            block_instance: None,
        });
        let full = (0.0, 0.0, 1e6 + 10.0, 1e6);
        let view = robust_view_bounds(&prims, full);
        assert!(view.2 < 20000.0 && view.3 < 20000.0, "view={view:?}");
    }

    #[test]
    fn region_numbering_and_pick() {
        let doc = build_demo_drawing();
        let refs = closed_region_refs(&doc);
        // COLUMN(2) + ROOM(2)，按图层名序全局编号 1..4
        assert_eq!(refs.len(), 4);
        assert_eq!(refs[0].number, 1);
        assert_eq!(region_global_number(&doc, "ROOM", 1), Some(4));
        // 点在房间1中心附近应拾取到该环
        let hit = nearest_closed_region(&doc, 2700.0, 2100.0, 100.0).expect("hit");
        assert_eq!(hit.layer, "ROOM");
        assert_eq!(hit.region_index, 0);
        // 点在柱子圆内优先小环
        let hit2 = nearest_closed_region(&doc, 1200.0, 1200.0, 100.0).expect("hit2");
        assert_eq!(hit2.layer, "COLUMN");
        // 远处无环
        assert!(nearest_closed_region(&doc, 50000.0, 50000.0, 100.0).is_none());
    }

    #[test]
    fn old_json_backfills_region_geometry() {
        // 模拟旧版 .gcsp：闭合环无 center/bounds、文档无 view_bounds
        let mut doc = build_demo_drawing();
        for stat in doc.layers.values_mut() {
            for r in stat.closed_regions.iter_mut() {
                r.center = (0.0, 0.0);
                r.bounds = (0.0, 0.0, 0.0, 0.0);
            }
        }
        doc.view_bounds = None;
        let json = doc.to_json().unwrap();
        let restored = CadDocument::from_json(&json).unwrap();
        assert!(restored.view_bounds.is_some());
        let refs = closed_region_refs(&restored);
        assert!(
            refs.iter().all(|r| (r.bounds.2 - r.bounds.0) > 0.0),
            "{refs:?}"
        );
    }

    #[test]
    fn render_badges_and_focus_and_inverse() {
        let doc = build_demo_drawing();
        let out = std::env::temp_dir().join("gcsp_render_test.png");
        let opts = CadRenderOptions {
            zoom: 1.0,
            show_region_badges: true,
            focus_bounds: Some(pad_bounds((0.0, 0.0, 5400.0, 4200.0), 0.25, 1000.0)),
            selected_region: Some(("ROOM".into(), 0)),
            ..Default::default()
        };
        render_cad_preview_png_ex(&doc, &out, 960, 600, &opts).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        // 画布中心应反算回 focus 中心附近
        let (wx, wy) = screen_to_world(&doc, 960, 600, &opts, 480.0, 300.0);
        assert!(
            (wx - 2700.0).abs() < 1.0 && (wy - 2100.0).abs() < 1.0,
            "{wx},{wy}"
        );
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn highlight_segment_draws_teal_line_and_label() {
        // v1.3.0-beta.1 段高亮：段中点附近应出现高亮红像素，
        // 无高亮时同位置不应有该红（与底图/图元色区分）
        let doc = build_demo_drawing();
        let base = CadRenderOptions {
            zoom: 1.0,
            focus_bounds: Some((0.0, 0.0, 5400.0, 4200.0)),
            ..Default::default()
        };
        let plain = render_cad_pixmap_for_test(&doc, 960, 600, &base, false);
        let mut opts = base.clone();
        opts.highlight_segments = vec![HighlightSegment {
            a: (1000.0, 2100.0),
            b: (4400.0, 2100.0),
            label: "W001 L3.40m T200".into(),
        }];
        let hi = render_cad_pixmap_for_test(&doc, 960, 600, &opts, false);
        let red_count = |pm: &tiny_skia::Pixmap| {
            pm.data()
                .chunks_exact(4)
                .filter(|px| px[0] < 90 && px[1] > 140 && px[2] > 110) // 青绿高亮
                .count()
        };
        assert!(
            red_count(&hi) > red_count(&plain) + 500,
            "highlight teal {} vs plain {}",
            red_count(&hi),
            red_count(&plain)
        );
        // 画布外段/非有限坐标不崩
        opts.highlight_segments = vec![
            HighlightSegment {
                a: (1e9, 1e9),
                b: (1e9 + 1000.0, 1e9),
                label: "W999".into(),
            },
            HighlightSegment {
                a: (f64::NAN, 0.0),
                b: (0.0, 0.0),
                label: String::new(),
            },
        ];
        let _ = render_cad_pixmap_for_test(&doc, 320, 200, &opts, false);
    }

    #[test]
    fn badge_visibility_threshold_and_aggregation() {
        // <=100 全画（与选中/悬停无关）
        assert!(badge_visibility(0, None, None).is_empty());
        assert!(badge_visibility(100, None, None).iter().all(|&v| v));
        assert!(badge_visibility(3, Some(0), Some(2)).iter().all(|&v| v));
        // >100 只画选中+悬停，选中必画
        let v = badge_visibility(101, Some(5), Some(90));
        assert_eq!(v.len(), 101);
        assert_eq!(v.iter().filter(|&&x| x).count(), 2);
        assert!(v[5] && v[90]);
        // 无选中/悬停时聚合模式一个不画；选中=悬停只画一个
        assert!(badge_visibility(500, None, None).iter().all(|&x| !x));
        let v = badge_visibility(500, Some(7), Some(7));
        assert_eq!(v.iter().filter(|&&x| x).count(), 1);
        assert!(v[7]);
        // 越界下标忽略，不崩
        let v = badge_visibility(200, Some(999), Some(3));
        assert_eq!(v.iter().filter(|&&x| x).count(), 1);
        assert!(v[3]);
        // 策略层：All 全画、SelectedAndHover 恒聚合、快速预览恒聚合
        assert!(
            badge_visibility_for(BadgeMode::All, 500, None, None, false)
                .iter()
                .all(|&x| x)
        );
        let v = badge_visibility_for(BadgeMode::SelectedAndHover, 3, Some(1), None, false);
        assert_eq!(v, vec![false, true, false]);
        let v = badge_visibility_for(BadgeMode::All, 3, Some(2), Some(0), true);
        assert_eq!(v, vec![true, false, true]);
        assert_eq!(BadgeMode::default(), BadgeMode::Auto);
    }

    #[test]
    fn marker_badge_styles_default_thins_to_dots() {
        use MarkerBadgeStyle::*;
        // 默认关：选中/悬停徽章，其余抽稀小点——间距 <28 只留一个，
        // 恰好 28 保留，放大（坐标拉开）后小点变多
        let pts = vec![
            (100.0, 100.0), // 0 选中
            (110.0, 100.0), // 1 距选中 10 <28 不画
            (200.0, 100.0), // 2 小点
            (220.0, 100.0), // 3 距 2 为 20 <28 不画
            (228.0, 100.0), // 4 距 2 恰好 28 保留
            (300.0, 100.0), // 5 悬停
            (310.0, 100.0), // 6 距悬停 10 <28 不画
        ];
        let s = marker_badge_styles(&pts, 960.0, 600.0, Some(0), Some(5), false, false);
        assert_eq!(s, vec![Badge, Hidden, Dot, Hidden, Dot, Badge, Hidden]);
        // 无选中/悬停：首个保留、近邻抽掉；坐标整体放大 4 倍（模拟
        // zoom 放大）后间距全 >=28，小点全保留
        let dense: Vec<(f64, f64)> = (0..10).map(|i| (100.0 + i as f64 * 10.0, 100.0)).collect();
        let s = marker_badge_styles(&dense, 960.0, 600.0, None, None, false, false);
        assert_eq!(s.iter().filter(|&&x| x == Dot).count(), 4); // 0/3/6/9
        let zoomed: Vec<(f64, f64)> = dense.iter().map(|&(x, y)| (x * 4.0, y * 4.0)).collect();
        let s = marker_badge_styles(&zoomed, 3840.0, 2400.0, None, None, false, false);
        assert!(s.iter().all(|&x| x == Dot));
        // 画布外点不画且不占用间距：边缘内侧点不被画布外近邻挤掉
        let pts = vec![(-20.0, 100.0), (5.0, 100.0), (f64::NAN, 0.0)];
        let s = marker_badge_styles(&pts, 960.0, 600.0, None, None, false, false);
        assert_eq!(s, vec![Hidden, Dot, Hidden]);
        // 选中在画布外仍 Badge（定位必达，渲染层再裁剪）；越界下标忽略
        let s = marker_badge_styles(&pts, 960.0, 600.0, Some(0), Some(999), false, false);
        assert_eq!(s[0], Badge);
        assert!(marker_badge_styles(&[], 960.0, 600.0, Some(0), None, false, false).is_empty());
    }

    #[test]
    fn marker_badge_styles_show_all_and_fast_preview() {
        use MarkerBadgeStyle::*;
        // 开关开：全部徽章，但上限 MARKER_BADGE_MAX，选中/悬停不受限
        let pts: Vec<(f64, f64)> = (0..600).map(|i| (i as f64 * 40.0, 100.0)).collect();
        let s = marker_badge_styles(&pts, 30000.0, 600.0, Some(599), Some(598), true, false);
        assert_eq!(
            s.iter().filter(|&&x| x == Badge).count(),
            MARKER_BADGE_MAX + 2
        );
        assert_eq!(s[MARKER_BADGE_MAX - 1], Badge);
        assert_eq!(s[MARKER_BADGE_MAX], Hidden);
        assert_eq!(s[598], Badge);
        assert_eq!(s[599], Badge);
        // 快速预览：无论开关，只画选中/悬停徽章，无小点
        for show_all in [false, true] {
            let s = marker_badge_styles(&pts, 30000.0, 600.0, Some(3), Some(7), show_all, true);
            assert_eq!(s.iter().filter(|&&x| x == Badge).count(), 2);
            assert!(s.iter().all(|&x| x != Dot));
            assert_eq!(s[3], Badge);
            assert_eq!(s[7], Badge);
        }
        // 默认选项即开关关（beta.28 默认不遮图纸）
        assert!(!CadRenderOptions::default().show_all_marker_badges);
        assert_eq!(CadRenderOptions::default().rebar_hover, None);
    }

    #[test]
    fn render_many_regions_badge_aggregation_no_crash() {
        // 150 个闭合环：Auto 聚合（选中+悬停）、All、快速预览均应正常渲染
        let mut doc = build_demo_drawing();
        let regions: Vec<ClosedRegionItem> = (0..150)
            .map(|i| {
                let x = (i % 15) as f64 * 600.0;
                let y = (i / 15) as f64 * 420.0;
                ClosedRegionItem::new(
                    "ROOM".into(),
                    500.0 * 400.0,
                    1800.0,
                    (x + 250.0, y + 200.0),
                    (x, y, x + 500.0, y + 400.0),
                )
            })
            .collect();
        doc.layers.get_mut("ROOM").unwrap().closed_regions = regions;
        assert_eq!(closed_region_refs(&doc).len(), 152); // ROOM 150 + COLUMN 2
        let out = std::env::temp_dir().join("gcsp_render_badges_agg_test.png");
        for opts in [
            CadRenderOptions {
                zoom: 1.0,
                show_region_badges: true,
                selected_region: Some(("ROOM".into(), 3)),
                hover_region: Some(("ROOM".into(), 77)),
                ..Default::default() // badge_mode=Auto 聚合
            },
            CadRenderOptions {
                zoom: 1.0,
                show_region_badges: true,
                badge_mode: BadgeMode::All,
                hover_region: Some(("ROOM".into(), 3)),
                ..Default::default()
            },
            CadRenderOptions {
                zoom: 1.0,
                show_region_badges: true,
                fast_preview: true,
                selected_region: Some(("ROOM".into(), 3)),
                hover_region: Some(("ROOM".into(), 3)), // 悬停=选中
                ..Default::default()
            },
            CadRenderOptions {
                zoom: 1.0,
                show_region_badges: true,
                badge_mode: BadgeMode::SelectedAndHover,
                selected_region: Some(("不存在的图层".into(), 9999)),
                hover_region: Some(("ROOM".into(), 9999)), // 越界不崩
                ..Default::default()
            },
        ] {
            render_cad_preview_png_ex(&doc, &out, 960, 600, &opts).unwrap();
            assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn render_rebar_markers() {
        // beta.8 平法标注画布标记：勾选/未勾选/定位选中均可渲染
        let doc = build_demo_drawing();
        let out = std::env::temp_dir().join("gcsp_render_rebar_test.png");
        let anns = parse_rebar_annotations(&doc.text_items);
        assert!(!anns.is_empty());
        let markers: Vec<(f64, f64, bool)> = anns
            .iter()
            .enumerate()
            .map(|(i, a)| (a.x, a.y, i % 2 == 0))
            .collect();
        // beta.28 默认（开关关）：选中/悬停徽章 + 抽稀小点；
        // 开关开：全部徽章。两种都应正常渲染
        for show_all in [false, true] {
            let opts = CadRenderOptions {
                zoom: 1.0,
                show_region_badges: true,
                rebar_markers: markers.clone(),
                rebar_selected: Some(0),
                rebar_hover: Some(markers.len() - 1),
                show_all_marker_badges: show_all,
                ..Default::default()
            };
            render_cad_preview_png_ex(&doc, &out, 960, 600, &opts).unwrap();
            assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        }
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn classify_categories() {
        use ComponentCategory::*;
        assert_eq!(classify_layer_category("A-WALL"), Wall);
        assert_eq!(classify_layer_category("墙体"), Wall);
        assert_eq!(classify_layer_category("S-COLUMN"), Column);
        assert_eq!(classify_layer_category("KZ1"), Column);
        assert_eq!(classify_layer_category("构造柱"), Column);
        assert_eq!(classify_layer_category("KL-2"), Beam);
        assert_eq!(classify_layer_category("梁"), Beam);
        assert_eq!(classify_layer_category("MC"), DoorWindow);
        assert_eq!(classify_layer_category("门窗"), DoorWindow);
        assert_eq!(classify_layer_category("AXIS"), Axis);
        assert_eq!(classify_layer_category("轴线"), Axis);
        assert_eq!(classify_layer_category("墙标注"), Annotation); // 标注优先于墙
        assert_eq!(classify_layer_category("DIM-尺寸"), Annotation);
        assert_eq!(classify_layer_category("ROOM"), Other);
        assert_eq!(classify_layer_category("SKETCH"), Other); // 短代码不误伤
        // beta.29 混凝土墙：剪力墙/核心筒/混凝土/SHEAR 预选混凝土墙，
        // 普通 WALL/墙体仍墙体；混凝土柱/梁/板不误判混凝土墙
        assert_eq!(classify_layer_category("剪力墙"), ConcreteWall);
        assert_eq!(classify_layer_category("S-核心筒"), ConcreteWall);
        assert_eq!(classify_layer_category("混凝土墙"), ConcreteWall);
        assert_eq!(classify_layer_category("砼墙"), ConcreteWall);
        assert_eq!(classify_layer_category("S-SHEAR-WALL"), ConcreteWall);
        assert_eq!(classify_layer_category("SHEARWALL"), ConcreteWall);
        assert_eq!(classify_layer_category("CORE-WALL"), ConcreteWall);
        assert_eq!(classify_layer_category("混凝土柱"), Column);
        assert_eq!(classify_layer_category("混凝土梁"), Beam);
        assert_eq!(classify_layer_category("混凝土板"), Other);
        assert_eq!(classify_layer_category("剪力墙标注"), Annotation);
        // beta.32 砖砌体墙：砖/砌体/填充墙/隔墙/内墙/外墙判 Wall，
        // 填充墙不被标注填充抢先；混凝土墙仍优先，砌块砌体不误判
        for name in [
            "砖墙",
            "砖砌体",
            "砌体",
            "砌体墙",
            "A-砌块",
            "加气混凝土砌块墙",
            "混凝土砌块",
            "填充墙",
            "A-填充墙-200",
            "隔墙",
            "轻质隔墙",
            "内墙",
            "外墙",
            "BRICK",
            "A-MASONRY",
            "INFILL-WALL",
            "PARTITION",
            "QITI",
            "建筑$0$填充墙",
            "建筑$0$砖砌体",
        ] {
            assert_eq!(classify_layer_category(name), Wall, "{name}");
        }
        assert_eq!(classify_layer_category("混凝土填充墙"), ConcreteWall);
        assert_eq!(classify_layer_category("混凝土墙"), ConcreteWall);
        assert_eq!(classify_layer_category("砖柱"), Column); // 柱优先于砖
        assert_eq!(classify_layer_category("砖基础"), Other); // 无墙字的基础不判墙
        assert_eq!(classify_layer_category("填充"), Annotation); // 纯填充仍标注
        assert_eq!(classify_layer_category("填充图案"), Annotation);
        assert_eq!(classify_layer_category("墙体填充"), Annotation);
        assert_eq!(classify_layer_category("填充墙标注"), Annotation);
        assert_eq!(classify_layer_category("砖墙标注"), Annotation);
        // 填充墙语义可计量（不被「填充」标不可计量排除识别）
        assert_eq!(
            classify_layer_semantic("填充墙", 0, 100.0, 0),
            LayerSemantic::Quantifiable
        );
        assert_eq!(
            classify_layer_semantic("填充", 0, 100.0, 0),
            LayerSemantic::NonQuantifiable
        );
        assert!(ConcreteWall.is_wall() && Wall.is_wall() && !Column.is_wall());
        assert_eq!(ConcreteWall.label(), "混凝土墙");
        assert_eq!(ComponentCategory::all().len(), 8);
        // beta.29 A8：天正/外部参照复合名只看 $0$ 后末段
        assert_eq!(classify_layer_category("建筑参照$0$WALL"), Wall);
        assert_eq!(classify_layer_category("建筑$0$[WALL]"), Wall);
        assert_eq!(classify_layer_category("xref$0$剪力墙"), ConcreteWall);
        assert_eq!(classify_layer_category("墙体参照$0$AXIS"), Axis); // 前缀不污染
        assert_eq!(classify_layer_category("A$0$B$0$S-COLUMN"), Column); // 多段取末段
        assert_eq!(classify_layer_category("$0$"), Other);
    }

    #[test]
    fn category_filter_and_fast_render() {
        let doc = build_demo_drawing();
        let out = std::env::temp_dir().join("gcsp_render_filter_test.png");
        let opts = CadRenderOptions {
            zoom: 1.0,
            show_region_badges: true,
            category_filter: Some(ComponentCategory::Column),
            fast_preview: true,
            ..Default::default()
        };
        render_cad_preview_png_ex(&doc, &out, 960, 600, &opts).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        // 闭合环带类别：COLUMN 环应为柱子
        let refs = closed_region_refs(&doc);
        assert!(
            refs.iter()
                .filter(|r| r.layer == "COLUMN")
                .all(|r| r.category == ComponentCategory::Column)
        );
    }

    #[test]
    fn builtin_dwg_roundtrip() {
        // 用 acadrust 自造一个 DWG（一条线），验证内置转换 DWG->DXF->现有解析全链路
        let mut doc = acadrust::CadDocument::new();
        let line = acadrust::Line::from_coords(0.0, 0.0, 0.0, 3000.0, 4000.0, 0.0);
        doc.add_entity(acadrust::EntityType::Line(line)).unwrap();
        let dwg = std::env::temp_dir().join("gcsp_roundtrip_test.dwg");
        acadrust::DwgWriter::write_to_file(&dwg, &doc).unwrap();
        let (dxf, note) = convert_dwg_to_temp_dxf(&dwg).expect("builtin convert should succeed");
        assert!(note.contains("内置"), "{note}");
        let cad = load_cad_file(&dwg).expect("load dwg via builtin");
        assert!(!cad.primitives.is_empty(), "primitives empty");
        let _ = std::fs::remove_file(&dwg);
        let _ = std::fs::remove_file(&dxf);
    }

    #[test]
    fn category_summaries_demo() {
        let doc = build_demo_drawing();
        let sums = category_summaries(&doc, 0.001);
        let wall = sums
            .iter()
            .find(|c| c.category == ComponentCategory::Wall)
            .unwrap();
        assert!((wall.total_length_m - 30.6).abs() < 1e-6);
        let col = sums
            .iter()
            .find(|c| c.category == ComponentCategory::Column)
            .unwrap();
        assert_eq!(col.region_count, 2);
        assert!(
            (col.closed_area_m2 - 0.392699).abs() < 1e-4,
            "{}",
            col.closed_area_m2
        );
        let door = sums
            .iter()
            .find(|c| c.category == ComponentCategory::DoorWindow)
            .unwrap();
        assert_eq!(door.block_count, 2);
        // NOTE 标注层不参与
        assert!(
            sums.iter()
                .all(|c| c.category != ComponentCategory::Annotation)
        );
    }

    #[test]
    fn insunits_parse_and_scale() {
        let dxf = "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1015\n  9\n$INSUNITS\n 70\n     4\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n  9\n$INSUNITS\n 70\n     6\n  0\nENDSEC\n  0\nEOF\n";
        // 只认 HEADER 段，ENTITIES 里的同名项不干扰
        assert_eq!(parse_insunits_from_dxf_text(dxf), Some(4));
        assert_eq!(
            parse_insunits_from_dxf_text("  0\nSECTION\n  2\nHEADER\n  0\nENDSEC\n"),
            None
        );
        assert_eq!(insunits_scale_to_m(4), Some((0.001, "mm")));
        assert_eq!(insunits_scale_to_m(6), Some((1.0, "m")));
        assert_eq!(insunits_scale_to_m(5), Some((0.01, "cm")));
        assert_eq!(insunits_scale_to_m(0), None); // 无单位
        assert_eq!(insunits_scale_to_m(99), None);
        // detect_unit：有声明用声明，无声明按图幅推断
        assert_eq!(
            detect_unit(Some(6), (0.0, 0.0, 9000.0, 4200.0)),
            (1.0, "m".to_string(), UnitSource::Insunits)
        );
        assert_eq!(
            detect_unit(None, (0.0, 0.0, 9000.0, 4200.0)),
            (0.001, "mm".to_string(), UnitSource::Inferred)
        );
        assert_eq!(
            detect_unit(Some(0), (0.0, 0.0, 9.0, 4.2)),
            (1.0, "m".to_string(), UnitSource::Inferred)
        );
    }

    fn write_min_dxf(name: &str, insunits: Option<i32>, x2: f64) -> std::path::PathBuf {
        let header_unit = insunits
            .map(|c| format!("  9\n$INSUNITS\n 70\n{c}\n"))
            .unwrap_or_default();
        let text = format!(
            "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1015\n{header_unit}  0\nENDSEC\n\
             \x20 0\nSECTION\n  2\nTABLES\n  0\nENDSEC\n\
             \x20 0\nSECTION\n  2\nBLOCKS\n  0\nENDSEC\n\
             \x20 0\nSECTION\n  2\nENTITIES\n  0\nLINE\n  8\nWALL\n 10\n0.0\n 20\n0.0\n 11\n{x2}\n 21\n0.0\n  0\nENDSEC\n  0\nEOF\n"
        );
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn load_dxf_unit_detection() {
        // $INSUNITS=6（米）：即使坐标跨度像 mm 也以声明为准
        let p = write_min_dxf("gcsp_unit_m_test.dxf", Some(6), 9000.0);
        let doc = load_cad_file(&p).expect("load dxf m");
        assert_eq!(doc.unit_source, UnitSource::Insunits);
        assert_eq!(doc.insunits_code, Some(6));
        assert_eq!(doc.scale, 1.0);
        assert_eq!(doc.unit_label, "m");
        let _ = std::fs::remove_file(&p);
        // 无声明、跨度 9000 -> 推断 mm；跨度 9 -> 推断 m
        let p = write_min_dxf("gcsp_unit_infer_mm_test.dxf", None, 9000.0);
        let doc = load_cad_file(&p).expect("load dxf infer mm");
        assert_eq!((doc.scale, doc.unit_source), (0.001, UnitSource::Inferred));
        let _ = std::fs::remove_file(&p);
        let p = write_min_dxf("gcsp_unit_infer_m_test.dxf", None, 9.0);
        let doc = load_cad_file(&p).expect("load dxf infer m");
        assert_eq!((doc.scale, doc.unit_source), (1.0, UnitSource::Inferred));
        let _ = std::fs::remove_file(&p);
    }

    /// 测试用 DXF 构造：每行 "组码 值" 转成标准两行一组码对。
    fn dxf_from_pairs(spec: &str) -> String {
        spec.lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .map(|l| {
                let (code, value) = l.split_once(' ').expect("pair line");
                format!("{code}\n{value}\n")
            })
            .collect()
    }

    fn write_dxf_spec(name: &str, spec: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, dxf_from_pairs(spec)).unwrap();
        path
    }

    #[test]
    fn block_expansion_wall_door_column_bulge_and_filters() {
        // 墙图块（0层双线）、门图块 M0921（弧+门扇+文字）、柱图块 KZ1×4
        // （镜像1 + 嵌套1 + 阵列2）、bulge 闭合环、冻结/关闭/图纸空间/
        // 不可见实体、冻结层上的 INSERT、无定义 INSERT。
        let spec = r#"
0 SECTION
2 HEADER
9 $ACADVER
1 AC1015
9 $INSUNITS
70 4
0 ENDSEC
0 SECTION
2 TABLES
0 TABLE
2 LAYER
70 7
0 LAYER
2 0
70 0
62 7
6 CONTINUOUS
0 LAYER
2 WALL
70 0
62 1
6 CONTINUOUS
0 LAYER
2 DOOR
70 0
62 3
6 CONTINUOUS
0 LAYER
2 COLUMN
70 0
62 5
6 CONTINUOUS
0 LAYER
2 BULGE
70 0
62 2
6 CONTINUOUS
0 LAYER
2 FROZEN
70 1
62 2
6 CONTINUOUS
0 LAYER
2 OFFLAYER
70 0
62 -4
6 CONTINUOUS
0 ENDTAB
0 ENDSEC
0 SECTION
2 BLOCKS
0 BLOCK
8 0
2 WALLBLK
70 0
10 0
20 0
30 0
3 WALLBLK
0 LINE
8 0
10 0
20 0
30 0
11 3600
21 0
31 0
0 LINE
8 0
10 0
20 240
30 0
11 3600
21 240
31 0
0 ENDBLK
8 0
0 BLOCK
8 0
2 M0921
70 0
10 0
20 0
30 0
3 M0921
0 ARC
8 0
62 0
10 0
20 0
30 0
40 900
50 0
51 90
0 LINE
8 0
62 0
10 0
20 0
30 0
11 900
21 0
31 0
0 TEXT
8 0
10 100
20 100
30 0
40 200
1 M0921
0 ENDBLK
8 0
0 BLOCK
8 0
2 KZ1
70 0
10 0
20 0
30 0
3 KZ1
0 LWPOLYLINE
8 0
62 0
90 4
70 1
10 -300
20 -300
10 300
20 -300
10 300
20 300
10 -300
20 300
0 CIRCLE
8 0
62 0
10 150
20 150
30 0
40 50
0 TEXT
8 0
10 -250
20 -250
30 0
40 150
1 KZ1
0 ENDBLK
8 0
0 BLOCK
8 0
2 WRAP
70 0
10 0
20 0
30 0
3 WRAP
0 INSERT
8 0
62 5
2 KZ1
10 0
20 0
30 0
0 ENDBLK
8 0
0 ENDSEC
0 SECTION
2 ENTITIES
0 INSERT
8 WALL
2 WALLBLK
10 0
20 0
30 0
0 INSERT
8 DOOR
2 M0921
10 5000
20 0
30 0
0 INSERT
8 COLUMN
62 5
2 KZ1
10 14000
20 0
30 0
41 -1
42 1
0 INSERT
8 COLUMN
62 5
2 WRAP
10 18000
20 0
30 0
0 INSERT
8 COLUMN
62 5
2 KZ1
10 22000
20 0
30 0
70 2
71 1
44 4000
45 0
0 INSERT
8 FROZEN
2 KZ1
10 30000
20 0
30 0
0 INSERT
8 0
2 NOPE
10 34000
20 0
30 0
0 LINE
8 WALL
10 0
20 5000
30 0
11 1000
21 5000
31 0
0 LWPOLYLINE
8 BULGE
90 4
70 1
10 0
20 10000
42 1
10 2000
20 10000
10 2000
20 11000
10 0
20 11000
0 LINE
8 FROZEN
10 0
20 20000
30 0
11 1000
21 20000
31 0
0 LINE
8 OFFLAYER
10 0
20 21000
30 0
11 1000
21 21000
31 0
0 LINE
67 1
8 WALL
10 0
20 22000
30 0
11 1000
21 22000
31 0
0 LINE
60 1
8 WALL
10 0
20 23000
30 0
11 1000
21 23000
31 0
0 ENDSEC
0 EOF
"#;
        let path = write_dxf_spec("gcsp_block_expand_test.dxf", spec);
        let doc = load_cad_file(&path).expect("load block dxf");
        let _ = std::fs::remove_file(&path);

        // 实例登记：墙1+门1+柱(镜像1+嵌套1+阵列2)+WRAP1+无定义1 = 8；
        // 冻结层上的 KZ1 INSERT 整块跳过、不登记
        assert_eq!(doc.block_instances.len(), 8, "{:?}", doc.block_instances);
        assert_eq!(doc.diagnostics.block_count, 8);
        let counts = count_blocks(&doc, &HashSet::new());
        let count_of = |name: &str| {
            counts
                .iter()
                .filter(|c| c.name == name)
                .map(|c| c.count)
                .sum::<usize>()
        };
        assert_eq!(count_of("KZ1"), 4);
        assert_eq!(count_of("M0921"), 1);
        assert_eq!(count_of("WALLBLK"), 1);
        assert_eq!(count_of("WRAP"), 1);
        // 嵌套 KZ1：parent 指向 WRAP 实例，depth=2，图层继承 COLUMN
        let nested = doc
            .block_instances
            .iter()
            .find(|b| b.name == "KZ1" && b.depth == 2)
            .expect("nested KZ1");
        assert_eq!(nested.layer, "COLUMN");
        assert_eq!(
            doc.block_instances[nested.parent_instance.unwrap()].name,
            "WRAP"
        );
        // 阵列两元素位置
        let array_xs: Vec<f64> = doc
            .block_instances
            .iter()
            .filter(|b| b.name == "KZ1" && b.x >= 22000.0)
            .map(|b| b.x)
            .collect();
        assert_eq!(array_xs, vec![22000.0, 26000.0]);

        // 展开图元：墙2+门2+柱(矩形+圆)×4=12；另 bulge 环+顶层线
        assert_eq!(doc.diagnostics.expanded_block_primitive_count, 12);
        assert_eq!(doc.primitives.len(), 14, "{:?}", doc.primitives);
        assert_eq!(doc.diagnostics.expanded_block_text_count, 5);
        assert_eq!(doc.text_items.len(), 5);
        assert!(doc.text_items.iter().all(|t| t.block_instance.is_some()));
        // 0 层继承 + ByBlock/ByLayer 颜色继承
        let wall_lines: Vec<&CadPrimitive> = doc
            .primitives
            .iter()
            .filter(|p| p.layer() == "WALL" && p.block_instance().is_some())
            .collect();
        assert_eq!(wall_lines.len(), 2);
        assert!(matches!(
            wall_lines[0],
            CadPrimitive::Line { color_idx: 1, .. }
        ));
        let door_arc = doc
            .primitives
            .iter()
            .find(|p| matches!(p, CadPrimitive::Arc { .. }))
            .expect("door arc");
        assert_eq!(door_arc.layer(), "DOOR");
        assert!(matches!(
            door_arc,
            CadPrimitive::Arc {
                color_idx: 3,
                cx,
                cy,
                r,
                ..
            } if (*cx - 5000.0).abs() < 1e-9 && *cy == 0.0 && (*r - 900.0).abs() < 1e-9
        ));
        let column_rects: Vec<&CadPrimitive> = doc
            .primitives
            .iter()
            .filter(|p| {
                p.layer() == "COLUMN" && matches!(p, CadPrimitive::Polyline { closed: true, .. })
            })
            .collect();
        assert_eq!(column_rects.len(), 4);
        assert!(
            column_rects
                .iter()
                .all(|p| matches!(p, CadPrimitive::Polyline { color_idx: 5, .. }))
        );
        // 镜像实例内偏心圆圆心 x 翻转：14000-150；嵌套/阵列为 +150
        let circle_cxs: Vec<f64> = doc
            .primitives
            .iter()
            .filter_map(|p| match p {
                CadPrimitive::Circle { cx, .. } => Some(*cx),
                _ => None,
            })
            .collect();
        assert_eq!(circle_cxs, vec![13850.0, 18150.0, 22150.0, 26150.0]);

        // 过滤诊断
        assert_eq!(doc.diagnostics.skipped_frozen_layer_count, 2);
        assert_eq!(doc.diagnostics.skipped_off_layer_count, 1);
        assert_eq!(doc.diagnostics.skipped_paper_space_count, 1);
        assert_eq!(doc.diagnostics.skipped_invisible_entity_count, 1);
        assert_eq!(doc.diagnostics.unresolved_block_count, 1);
        assert!(!doc.layers.contains_key("FROZEN"));
        assert!(!doc.layers.contains_key("OFFLAYER"));

        // bulge 闭合环：矩形 2000×1000 + 半圆（r=1000）面积/周长精确修正
        let bulge_region = &doc.layers["BULGE"].closed_regions[0];
        let expect_area = 2_000_000.0 + std::f64::consts::PI * 1_000_000.0 / 2.0;
        assert!(
            (bulge_region.area_raw - expect_area).abs() < 1.0,
            "{} vs {expect_area}",
            bulge_region.area_raw
        );
        let expect_peri = std::f64::consts::PI * 1000.0 + 4000.0;
        assert!((bulge_region.perimeter_raw - expect_peri).abs() < 1.0);
        assert!(
            (bulge_region.bounds.1 - 9000.0).abs() < 1.0,
            "{:?}",
            bulge_region.bounds
        );

        // 几何候选：门1（弧几何，非图块名候选）、柱4（各属不同实例）、墙1
        let cands = detect_geometry_candidates(&doc);
        let doors: Vec<&GeoCandidate> = cands.iter().filter(|c| c.kind == GeoKind::Door).collect();
        assert_eq!(doors.len(), 1, "{cands:?}");
        assert!(!doors[0].is_block_name_candidate);
        assert!(doors[0].block_instance.is_some());
        let columns: Vec<&GeoCandidate> =
            cands.iter().filter(|c| c.kind == GeoKind::Column).collect();
        assert_eq!(columns.len(), 4, "{cands:?}");
        let mut col_instances: Vec<usize> =
            columns.iter().filter_map(|c| c.block_instance).collect();
        col_instances.sort_unstable();
        col_instances.dedup();
        assert_eq!(col_instances.len(), 4);
        let walls: Vec<&GeoCandidate> = cands.iter().filter(|c| c.kind == GeoKind::Wall).collect();
        assert_eq!(walls.len(), 1, "{cands:?}");
        assert!(walls[0].block_instance.is_some());
    }

    #[test]
    fn block_expansion_rotation_mirror_ellipse_and_old_polyline_bulge() {
        // ROT 块基点 (100,100)：插入 (5000,5000)、旋转90°、缩放(2,-2)
        // 镜像+旋转下弧起止角交换；CIRC 非均匀缩放变椭圆折线；
        // 旧式 POLYLINE/VERTEX bulge=-1 弧段面积修正（矩形−半圆）。
        let spec = r#"
0 SECTION
2 HEADER
9 $INSUNITS
70 4
0 ENDSEC
0 SECTION
2 BLOCKS
0 BLOCK
8 0
2 ROT
70 0
10 100
20 100
30 0
3 ROT
0 LINE
8 0
10 100
20 100
30 0
11 1100
21 100
31 0
0 ARC
8 0
10 100
20 100
30 0
40 500
50 0
51 90
0 ENDBLK
8 0
0 BLOCK
8 0
2 CIRC
70 0
10 0
20 0
30 0
3 CIRC
0 CIRCLE
8 0
10 0
20 0
30 0
40 500
0 ENDBLK
8 0
0 ENDSEC
0 SECTION
2 ENTITIES
0 INSERT
8 0
2 ROT
10 5000
20 5000
30 0
41 2
42 -2
50 90
0 INSERT
8 0
2 CIRC
10 0
20 0
30 0
41 2
42 1
0 POLYLINE
8 0
66 1
70 1
0 VERTEX
8 0
10 10000
20 0
30 0
42 -1
0 VERTEX
8 0
10 12000
20 0
30 0
0 VERTEX
8 0
10 12000
20 2000
30 0
0 VERTEX
8 0
10 10000
20 2000
30 0
0 SEQEND
8 0
0 ENDSEC
0 EOF
"#;
        let path = write_dxf_spec("gcsp_block_transform_test.dxf", spec);
        let doc = load_cad_file(&path).expect("load transform dxf");
        let _ = std::fs::remove_file(&path);

        let line = doc
            .primitives
            .iter()
            .find(|p| matches!(p, CadPrimitive::Line { .. }))
            .expect("rotated line");
        assert!(
            matches!(line, CadPrimitive::Line { x1, y1, x2, y2, .. }
                if (*x1 - 5000.0).abs() < 1e-6 && (*y1 - 5000.0).abs() < 1e-6
                    && (*x2 - 5000.0).abs() < 1e-6 && (*y2 - 7000.0).abs() < 1e-6),
            "{line:?}"
        );
        let arc = doc
            .primitives
            .iter()
            .find(|p| matches!(p, CadPrimitive::Arc { .. }))
            .expect("mirrored arc");
        assert!(
            matches!(arc, CadPrimitive::Arc { cx, cy, r, start_deg, end_deg, .. }
                if (*cx - 5000.0).abs() < 1e-6 && (*cy - 5000.0).abs() < 1e-6
                    && (*r - 1000.0).abs() < 1e-6
                    && start_deg.abs() < 1e-6 && (*end_deg - 90.0).abs() < 1e-6),
            "{arc:?}"
        );
        // 椭圆折线：闭合、范围 2000×1000、面积 π·1000·500
        let ellipse = doc
            .primitives
            .iter()
            .find(|p| {
                matches!(p, CadPrimitive::Polyline { closed: true, pts, .. } if pts.len() > 8)
                    && p.block_instance() == Some(1)
            })
            .expect("ellipse polyline");
        if let CadPrimitive::Polyline { pts, .. } = ellipse {
            let b = points_bounds(pts);
            assert!(
                (b.0 + 1000.0).abs() < 1.0 && (b.2 - 1000.0).abs() < 1.0,
                "{b:?}"
            );
            assert!(
                (b.1 + 500.0).abs() < 1.0 && (b.3 - 500.0).abs() < 1.0,
                "{b:?}"
            );
        }
        let ellipse_region = doc.layers["0"]
            .closed_regions
            .iter()
            .find(|r| r.block_instance == Some(1))
            .expect("ellipse region");
        let expect = std::f64::consts::PI * 1000.0 * 500.0;
        assert!((ellipse_region.area_raw - expect).abs() < 1.0);
        // 旧式多段线 bulge 面积：2000×2000 矩形 − 半圆 r=1000
        let bulge_region = doc.layers["0"]
            .closed_regions
            .iter()
            .find(|r| r.block_instance.is_none())
            .expect("old polyline region");
        let expect = 4_000_000.0 - std::f64::consts::PI * 1_000_000.0 / 2.0;
        assert!(
            (bulge_region.area_raw - expect).abs() < 1.0,
            "{} vs {expect}",
            bulge_region.area_raw
        );
    }

    #[test]
    fn block_expansion_depth_limit_breaks_cycle() {
        // LOOP 块自引用：展开到深度上限 8 为止，第 9 层实例只计数
        let spec = r#"
0 SECTION
2 BLOCKS
0 BLOCK
8 0
2 LOOP
70 0
10 0
20 0
30 0
3 LOOP
0 LINE
8 0
10 0
20 0
30 0
11 100
21 0
31 0
0 INSERT
8 0
2 LOOP
10 1000
20 0
30 0
0 ENDBLK
8 0
0 ENDSEC
0 SECTION
2 ENTITIES
0 INSERT
8 0
2 LOOP
10 0
20 0
30 0
0 ENDSEC
0 EOF
"#;
        let path = write_dxf_spec("gcsp_block_cycle_test.dxf", spec);
        let doc = load_cad_file(&path).expect("load cycle dxf");
        let _ = std::fs::remove_file(&path);
        assert_eq!(doc.primitives.len(), MAX_BLOCK_EXPAND_DEPTH);
        assert_eq!(doc.block_instances.len(), MAX_BLOCK_EXPAND_DEPTH + 1);
        assert_eq!(doc.diagnostics.skipped_block_depth_count, 1);
        assert_eq!(
            doc.block_instances.last().unwrap().depth,
            MAX_BLOCK_EXPAND_DEPTH + 1
        );
    }

    #[test]
    fn old_json_without_block_instance_fields() {
        // 旧工程文件：各结构无 block_instance 等新字段，serde 默认兼容
        let prim: CadPrimitive = serde_json::from_str(
            r#"{"Line":{"layer":"W","x1":0.0,"y1":0.0,"x2":1.0,"y2":0.0,"color_idx":7}}"#,
        )
        .unwrap();
        assert_eq!(prim.block_instance(), None);
        let inst: BlockInstance =
            serde_json::from_str(r#"{"layer":"DOOR","name":"M0921","x":1.0,"y":2.0}"#).unwrap();
        assert_eq!(inst.parent_instance, None);
        assert_eq!(inst.depth, 0);
        let text: CadTextItem =
            serde_json::from_str(r#"{"layer":"T","text":"KZ1","x":0.0,"y":0.0}"#).unwrap();
        assert_eq!(text.block_instance, None);
        let region: ClosedRegionItem =
            serde_json::from_str(r#"{"layer":"C","area_raw":1.0,"perimeter_raw":4.0}"#).unwrap();
        assert_eq!(region.block_instance, None);
        let diag: ImportDiagnostics = serde_json::from_str("{}").unwrap();
        assert_eq!(diag.expanded_block_primitive_count, 0);
        assert_eq!(diag.skipped_paper_space_count, 0);
        let cand: GeoCandidate = serde_json::from_str(
            r#"{"kind":"Door","confidence":0.9,"center":[0.0,0.0],"bounds":[0.0,0.0,1.0,1.0],"length_m":0.9,"area_m2":0.0,"width_m":0.9,"label":"门","layer":"DOOR"}"#,
        )
        .unwrap();
        assert_eq!(cand.block_instance, None);
        assert!(!cand.is_block_name_candidate);
        // 新字段往返保留
        let mut doc = build_demo_drawing();
        doc.primitives[0].set_block_instance(Some(0));
        let restored = CadDocument::from_json(&doc.to_json().unwrap()).unwrap();
        assert_eq!(restored.primitives[0].block_instance(), Some(0));
    }

    #[test]
    fn scan_layer_flags_only_from_layer_table() {
        let text = dxf_from_pairs(
            "0 SECTION\n2 TABLES\n0 TABLE\n2 LAYER\n0 LAYER\n2 FROZEN\n70 1\n62 2\n0 LAYER\n2 WALL\n70 4\n62 1\n0 ENDTAB\n0 ENDSEC\n0 SECTION\n2 ENTITIES\n0 INSERT\n8 WALL\n2 X\n70 2\n0 ENDSEC\n0 EOF\n",
        );
        let flags = super::block_expand::scan_dxf_layer_flags(&text);
        assert_eq!(flags.get("FROZEN"), Some(&1));
        assert_eq!(flags.get("WALL"), Some(&4)); // 锁定 bit4，非冻结
        assert_eq!(flags.len(), 2);
    }

    #[test]
    fn manual_scale_setting() {
        let mut doc = build_demo_drawing();
        doc.set_manual_unit(DrawingUnit::Meter);
        assert_eq!(
            (doc.scale, doc.unit_source, doc.unit_label.as_str()),
            (1.0, UnitSource::Manual, "m")
        );
        doc.set_manual_scale(0.01, "cm").unwrap();
        assert_eq!((doc.scale, doc.unit_source), (0.01, UnitSource::Manual));
        assert!(doc.set_manual_scale(0.0, "x").is_err());
        assert!(doc.set_manual_scale(-1.0, "x").is_err());
        assert!(doc.set_manual_scale(f64::NAN, "x").is_err());
        assert_eq!(doc.scale, 0.01); // 失败不改原值
    }

    #[test]
    fn old_json_unit_defaults() {
        // 旧 .gcsp 无 scale/unit_source/block_instances：默认 mm + 推断 + 空实例
        let doc = build_demo_drawing();
        let mut v: serde_json::Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
        let obj = v.as_object_mut().unwrap();
        for k in [
            "scale",
            "unit_source",
            "unit_label",
            "insunits_code",
            "block_instances",
        ] {
            obj.remove(k);
        }
        let restored = CadDocument::from_json(&v.to_string()).unwrap();
        assert_eq!(restored.scale, 0.001);
        assert_eq!(restored.unit_source, UnitSource::Inferred);
        assert_eq!(restored.unit_label, "mm");
        assert_eq!(restored.insunits_code, None);
        assert!(restored.block_instances.is_empty());
        // 无实例时计数退回 block_counts，且队列提示图块无位置
        let counts = count_blocks(&restored, &HashSet::new());
        assert_eq!(counts.len(), 1);
        assert_eq!((counts[0].total, counts[0].count), (2, 2));
        assert!(
            uncertain_items(&restored)
                .iter()
                .any(|i| i.kind == UncertainKind::BlockInstancesMissing)
        );
    }

    #[test]
    fn measure_distance_and_polyline() {
        let d = measure_distance((0.0, 0.0), (3000.0, 4000.0), 0.001);
        assert_eq!(d.raw, 5000.0);
        assert_eq!(d.meters, 5.0);
        assert_eq!((d.dx_raw, d.dy_raw), (3000.0, 4000.0));
        let open =
            measure_polyline_length(&[(0.0, 0.0), (3000.0, 0.0), (3000.0, 4000.0)], false, 0.001);
        assert_eq!(
            (open.raw, open.meters, open.segment_count),
            (7000.0, 7.0, 2)
        );
        let closed = measure_polyline_length(
            &[(0.0, 0.0), (3000.0, 0.0), (3000.0, 4000.0), (0.0, 4000.0)],
            true,
            0.001,
        );
        assert_eq!((closed.raw, closed.segment_count), (14000.0, 4));
    }

    #[test]
    fn point_in_polygon_cases() {
        // 凹多边形（L 形）
        let l = [
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 5.0),
            (5.0, 5.0),
            (5.0, 10.0),
            (0.0, 10.0),
        ];
        assert!(point_in_polygon((2.0, 7.0), &l));
        assert!(point_in_polygon((7.0, 2.0), &l));
        assert!(!point_in_polygon((7.0, 7.0), &l)); // 凹口外
        assert!(!point_in_polygon((20.0, 2.0), &l));
        assert!(point_in_polygon((0.0, 5.0), &l)); // 边界算内
        assert!(point_in_polygon((10.0, 0.0), &l)); // 顶点算内
        assert!(!point_in_polygon((1.0, 1.0), &[(0.0, 0.0), (2.0, 0.0)])); // 退化
    }

    #[test]
    fn pick_closed_area_at_point() {
        let doc = build_demo_drawing(); // mm, scale=0.001
        let room = measure_closed_area_at(&doc, 2700.0, 2100.0).expect("room1");
        assert_eq!((room.layer.as_str(), room.region_index), ("ROOM", 0));
        assert_eq!(room.number, region_global_number(&doc, "ROOM", 0));
        assert!((room.area_m2 - 22.68).abs() < 1e-9, "{}", room.area_m2);
        assert!((room.perimeter_m - 19.2).abs() < 1e-9);
        // 柱子圆内：取小环（圆），类别柱子
        let col = measure_closed_area_at(&doc, 1200.0, 1200.0).expect("column");
        assert_eq!(col.layer, "COLUMN");
        assert_eq!(col.category, ComponentCategory::Column);
        assert!((col.area_m2 - 0.19635).abs() < 1e-4, "{}", col.area_m2);
        // 环外（包围盒就近拾取能命中、点在环内不能）与远处均无
        assert!(measure_closed_area_at(&doc, 4500.0, -100.0).is_none());
        assert!(measure_closed_area_at(&doc, 50000.0, 50000.0).is_none());
        // 隐藏图层不拾取
        let mut doc2 = build_demo_drawing();
        doc2.layers.get_mut("ROOM").unwrap().visible = false;
        assert!(measure_closed_area_at(&doc2, 2700.0, 2100.0).is_none());
    }

    #[test]
    fn block_count_exclusion() {
        let doc = build_demo_drawing();
        let refs = block_instance_refs(&doc);
        assert_eq!(refs.len(), 2);
        assert_eq!((refs[0].index, refs[0].name.as_str()), (0, "DOOR_900"));
        // 按索引排除
        let counts = count_blocks(&doc, &HashSet::from([0usize]));
        assert_eq!(counts.len(), 1);
        assert_eq!(
            (counts[0].total, counts[0].excluded, counts[0].count),
            (2, 1, 1)
        );
        // 按位置排除（容差内命中第二个）
        let counts = count_blocks_excluding_positions(&doc, &[(7200.0, 4200.0)], 10.0);
        assert_eq!((counts[0].excluded, counts[0].count), (1, 1));
        let counts = count_blocks_excluding_positions(&doc, &[(0.0, 0.0)], 10.0);
        assert_eq!(counts[0].count, 2); // 容差外不排除
        // 点选找实例
        assert_eq!(block_indices_near(&doc, 4490.0, 5.0, 100.0), vec![0]);
        assert!(block_indices_near(&doc, 0.0, 0.0, 100.0).is_empty());
    }

    #[test]
    fn snap_endpoint_and_center() {
        let doc = build_demo_drawing();
        // 靠近墙线端点 (9000,4200)
        let s = snap_point(&doc, 8990.0, 4210.0, 100.0).expect("endpoint");
        assert_eq!(s.kind, SnapKind::Endpoint);
        assert_eq!((s.x, s.y), (9000.0, 4200.0));
        // 靠近柱子圆心 (1200,1200)，容差内无更近端点
        let s = snap_point(&doc, 1210.0, 1190.0, 100.0).expect("center");
        assert_eq!(s.kind, SnapKind::Center);
        assert_eq!((s.x, s.y, s.layer.as_str()), (1200.0, 1200.0, "COLUMN"));
        // 容差外无吸附
        assert!(snap_point(&doc, 4500.0, 2100.0, 10.0).is_none());
        assert!(snap_point(&doc, f64::NAN, 0.0, 100.0).is_none());
        // 弧端点：圆心 (0,0) r=1000，0° 端点 (1000,0)
        let mut doc2 = build_demo_drawing();
        doc2.primitives.push(CadPrimitive::Arc {
            layer: "WALL".into(),
            cx: 0.0,
            cy: 0.0,
            r: 1000.0,
            start_deg: 0.0,
            end_deg: 90.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc2, 1005.0, -5.0, 50.0).expect("arc endpoint");
        assert_eq!(s.kind, SnapKind::Endpoint);
        assert!((s.x - 1000.0).abs() < 1e-9 && s.y.abs() < 1e-9, "{s:?}");
    }

    #[test]
    fn snap_intersection_segments() {
        let mut doc = build_demo_drawing();
        // 两线交叉于 (21000,21000)，远离示例图几何
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 20000.0,
            y1: 20000.0,
            x2: 22000.0,
            y2: 22000.0,
            color_idx: 7,
            block_instance: None,
        });
        doc.primitives.push(CadPrimitive::Line {
            layer: "DOOR".into(),
            x1: 20000.0,
            y1: 22000.0,
            x2: 22000.0,
            y2: 20000.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc, 21030.0, 20970.0, 200.0).expect("crossing");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert_eq!(s.kind.label(), "交点");
        assert!(
            (s.x - 21000.0).abs() < 1e-9 && (s.y - 21000.0).abs() < 1e-9,
            "{s:?}"
        );
        assert_eq!(s.layer, "WALL×DOOR"); // 跨层交点标注两层来源
        // 距离优先：更近的端点胜过交点
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 21035.0,
            y1: 20975.0,
            x2: 21800.0,
            y2: 20975.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc, 21030.0, 20970.0, 200.0).expect("nearer endpoint");
        assert_eq!(s.kind, SnapKind::Endpoint);
        assert_eq!((s.x, s.y), (21035.0, 20975.0));

        // 多段线段与直线交点
        doc.primitives.push(CadPrimitive::Polyline {
            layer: "ROOM".into(),
            pts: vec![(30000.0, 20000.0), (32000.0, 20000.0), (32000.0, 22000.0)],
            closed: false,
            color_idx: 7,
            block_instance: None,
        });
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 31000.0,
            y1: 19000.0,
            x2: 31000.0,
            y2: 21000.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc, 31020.0, 20030.0, 200.0).expect("polyline crossing");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 31000.0).abs() < 1e-9 && (s.y - 20000.0).abs() < 1e-9,
            "{s:?}"
        );

        // 闭合多段线的闭合段（末点->首点）也参与求交
        doc.primitives.push(CadPrimitive::Polyline {
            layer: "ROOM".into(),
            pts: vec![(40000.0, 20000.0), (42000.0, 20000.0), (41000.0, 22000.0)],
            closed: true,
            color_idx: 7,
            block_instance: None,
        });
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 39800.0,
            y1: 21000.0,
            x2: 40800.0,
            y2: 21000.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc, 40520.0, 20980.0, 200.0).expect("closing seg crossing");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 40500.0).abs() < 1e-9 && (s.y - 21000.0).abs() < 1e-9,
            "{s:?}"
        );

        // T 形交点恰在端点上：同距时端点优先于交点
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 50000.0,
            y1: 20000.0,
            x2: 52000.0,
            y2: 20000.0,
            color_idx: 7,
            block_instance: None,
        });
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 51000.0,
            y1: 20000.0,
            x2: 51000.0,
            y2: 22000.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc, 51000.0, 20000.0, 100.0).expect("t junction");
        assert_eq!(s.kind, SnapKind::Endpoint);
        assert_eq!((s.x, s.y), (51000.0, 20000.0));

        // 共线重叠 / 平行线无单点交点，端点又在容差外 -> 无吸附
        let mut doc2 = build_demo_drawing();
        doc2.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 20000.0,
            y1: 20000.0,
            x2: 22000.0,
            y2: 20000.0,
            color_idx: 7,
            block_instance: None,
        });
        doc2.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 21000.0,
            y1: 20000.0,
            x2: 23000.0,
            y2: 20000.0,
            color_idx: 7,
            block_instance: None,
        });
        doc2.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 20000.0,
            y1: 20100.0,
            x2: 22000.0,
            y2: 20100.0,
            color_idx: 7,
            block_instance: None,
        });
        assert!(snap_point(&doc2, 21500.0, 20010.0, 50.0).is_none());
        assert!(snap_point(&doc2, 21500.0, 20050.0, 100.0).is_none());

        // 不可见图层的线不参与求交
        let mut doc3 = build_demo_drawing();
        doc3.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 20000.0,
            y1: 20000.0,
            x2: 22000.0,
            y2: 22000.0,
            color_idx: 7,
            block_instance: None,
        });
        doc3.primitives.push(CadPrimitive::Line {
            layer: "DOOR".into(),
            x1: 20000.0,
            y1: 22000.0,
            x2: 22000.0,
            y2: 20000.0,
            color_idx: 7,
            block_instance: None,
        });
        doc3.layers.get_mut("DOOR").unwrap().visible = false;
        assert!(snap_point(&doc3, 21000.0, 21000.0, 200.0).is_none());
    }

    #[test]
    fn snap_intersection_line_circle_arc() {
        let mut doc = build_demo_drawing();
        doc.primitives.push(CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 21000.0,
            cy: 21000.0,
            r: 1000.0,
            color_idx: 1,
            block_instance: None,
        });
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 19500.0,
            y1: 21000.0,
            x2: 22500.0,
            y2: 21000.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc, 22030.0, 21020.0, 200.0).expect("line-circle");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 22000.0).abs() < 1e-9 && (s.y - 21000.0).abs() < 1e-9,
            "{s:?}"
        );
        assert_eq!(s.layer, "WALL×COLUMN");
        // 相切：单交点
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 19500.0,
            y1: 22000.0,
            x2: 22500.0,
            y2: 22000.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc, 21010.0, 21990.0, 100.0).expect("tangent");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 21000.0).abs() < 1e-6 && (s.y - 22000.0).abs() < 1e-6,
            "{s:?}"
        );

        // 弧：交点须落在弧段角度内，弧外延长线交点不吸附
        let mut doc2 = build_demo_drawing();
        doc2.primitives.push(CadPrimitive::Arc {
            layer: "COLUMN".into(),
            cx: 21000.0,
            cy: 21000.0,
            r: 1000.0,
            start_deg: 0.0,
            end_deg: 90.0,
            color_idx: 1,
            block_instance: None,
        });
        doc2.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 19500.0,
            y1: 21000.0,
            x2: 22500.0,
            y2: 21000.0,
            color_idx: 7,
            block_instance: None,
        });
        assert!(snap_point(&doc2, 20020.0, 21010.0, 200.0).is_none());
        doc2.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 20000.0,
            y1: 20000.0,
            x2: 22000.0,
            y2: 22000.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc2, 21720.0, 21690.0, 200.0).expect("line-arc");
        assert_eq!(s.kind, SnapKind::Intersection);
        let e = 21000.0 + 1000.0 / std::f64::consts::SQRT_2;
        assert!((s.x - e).abs() < 1e-6 && (s.y - e).abs() < 1e-6, "{s:?}");
    }

    #[test]
    fn snap_intersection_circle_circle_arc() {
        // 圆-圆：两圆心距 1500、半径各 1000，交点 (21750, 21000±√(1000²-750²))
        let mut doc = build_demo_drawing();
        doc.primitives.push(CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 21000.0,
            cy: 21000.0,
            r: 1000.0,
            color_idx: 1,
            block_instance: None,
        });
        doc.primitives.push(CadPrimitive::Circle {
            layer: "WALL".into(),
            cx: 22500.0,
            cy: 21000.0,
            r: 1000.0,
            color_idx: 7,
            block_instance: None,
        });
        let h = (1000.0f64.powi(2) - 750.0f64.powi(2)).sqrt();
        let s = snap_point(&doc, 21780.0, 21000.0 + h - 20.0, 200.0).expect("circle-circle upper");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 21750.0).abs() < 1e-9 && (s.y - (21000.0 + h)).abs() < 1e-9,
            "{s:?}"
        );
        assert_eq!(s.layer, "COLUMN×WALL");
        // 下交点同样可吸附（取最近者）
        let s = snap_point(&doc, 21720.0, 21000.0 - h + 20.0, 200.0).expect("circle-circle lower");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!((s.y - (21000.0 - h)).abs() < 1e-9, "{s:?}");
        // 相切：单交点
        doc.primitives.push(CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 31000.0,
            cy: 21000.0,
            r: 1000.0,
            color_idx: 1,
            block_instance: None,
        });
        doc.primitives.push(CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 33000.0,
            cy: 21000.0,
            r: 1000.0,
            color_idx: 1,
            block_instance: None,
        });
        let s = snap_point(&doc, 32010.0, 20990.0, 100.0).expect("circle tangent");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 32000.0).abs() < 1e-9 && (s.y - 21000.0).abs() < 1e-9,
            "{s:?}"
        );
        assert_eq!(s.layer, "COLUMN"); // 同层只写一层
        // 相离 / 内含 / 同心无交点，圆心又在容差外 -> 无吸附
        let mut doc2 = build_demo_drawing();
        doc2.primitives.push(CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 21000.0,
            cy: 21000.0,
            r: 1000.0,
            color_idx: 1,
            block_instance: None,
        });
        doc2.primitives.push(CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 24000.0,
            cy: 21000.0,
            r: 1000.0,
            color_idx: 1,
            block_instance: None,
        });
        doc2.primitives.push(CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 21000.0,
            cy: 21000.0,
            r: 400.0,
            color_idx: 1,
            block_instance: None,
        });
        assert!(snap_point(&doc2, 22500.0, 21000.0, 100.0).is_none());

        // 弧-弧：上交点在两弧角度内可吸附，下交点在弧外不吸附
        let mut doc3 = build_demo_drawing();
        doc3.primitives.push(CadPrimitive::Arc {
            layer: "COLUMN".into(),
            cx: 21000.0,
            cy: 21000.0,
            r: 1000.0,
            start_deg: 0.0,
            end_deg: 90.0,
            color_idx: 1,
            block_instance: None,
        });
        doc3.primitives.push(CadPrimitive::Arc {
            layer: "WALL".into(),
            cx: 22500.0,
            cy: 21000.0,
            r: 1000.0,
            start_deg: 90.0,
            end_deg: 180.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc3, 21780.0, 21000.0 + h - 20.0, 200.0).expect("arc-arc");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 21750.0).abs() < 1e-9 && (s.y - (21000.0 + h)).abs() < 1e-9,
            "{s:?}"
        );
        assert_eq!(s.layer, "COLUMN×WALL");
        assert!(
            snap_point(&doc3, 21750.0, 21000.0 - h, 100.0).is_none(),
            "弧外交点不应吸附"
        );
        // 圆-弧：整圆与弧的上交点可吸附
        let mut doc4 = build_demo_drawing();
        doc4.primitives.push(CadPrimitive::Circle {
            layer: "COLUMN".into(),
            cx: 21000.0,
            cy: 21000.0,
            r: 1000.0,
            color_idx: 1,
            block_instance: None,
        });
        doc4.primitives.push(CadPrimitive::Arc {
            layer: "WALL".into(),
            cx: 22500.0,
            cy: 21000.0,
            r: 1000.0,
            start_deg: 90.0,
            end_deg: 180.0,
            color_idx: 7,
            block_instance: None,
        });
        let s = snap_point(&doc4, 21780.0, 21000.0 + h - 20.0, 200.0).expect("circle-arc");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!((s.y - (21000.0 + h)).abs() < 1e-9, "{s:?}");
        assert!(
            snap_point(&doc4, 21750.0, 21000.0 - h, 100.0).is_none(),
            "圆-弧的弧外交点不应吸附"
        );
    }

    #[test]
    fn snap_intersection_large_and_dense() {
        // 大图：2 万条远处线段，粗筛后只剩交叉对，求交不做 O(n²) 全扫
        let mut doc = build_demo_drawing();
        for i in 0..20000usize {
            let x = 100000.0 + (i % 200) as f64 * 100.0;
            let y = 100000.0 + (i / 200) as f64 * 100.0;
            doc.primitives.push(CadPrimitive::Line {
                layer: "WALL".into(),
                x1: x,
                y1: y,
                x2: x + 50.0,
                y2: y + 50.0,
                color_idx: 7,
                block_instance: None,
            });
        }
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 20000.0,
            y1: 20000.0,
            x2: 22000.0,
            y2: 22000.0,
            color_idx: 7,
            block_instance: None,
        });
        doc.primitives.push(CadPrimitive::Line {
            layer: "WALL".into(),
            x1: 20000.0,
            y1: 22000.0,
            x2: 22000.0,
            y2: 20000.0,
            color_idx: 7,
            block_instance: None,
        });
        let t0 = std::time::Instant::now();
        let s = snap_point(&doc, 21010.0, 20990.0, 200.0).expect("large crossing");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 21000.0).abs() < 1e-9 && (s.y - 21000.0).abs() < 1e-9,
            "{s:?}"
        );
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            t0.elapsed()
        );

        // 密集：1000 条线同过一点，候选截断后仍能吸附到公共交点
        let mut doc2 = build_demo_drawing();
        for i in 0..1000usize {
            let ang = (i as f64 * 0.18).to_radians();
            let (dx, dy) = (1000.0 * ang.cos(), 1000.0 * ang.sin());
            doc2.primitives.push(CadPrimitive::Line {
                layer: "WALL".into(),
                x1: 30000.0 - dx,
                y1: 30000.0 - dy,
                x2: 30000.0 + dx,
                y2: 30000.0 + dy,
                color_idx: 7,
                block_instance: None,
            });
        }
        let s = snap_point(&doc2, 30010.0, 29995.0, 100.0).expect("dense crossing");
        assert_eq!(s.kind, SnapKind::Intersection);
        assert!(
            (s.x - 30000.0).abs() < 1e-6 && (s.y - 30000.0).abs() < 1e-6,
            "{s:?}"
        );
    }

    #[test]
    fn render_excluded_block_markers() {
        // 示例图图块：#0 (4500,0) #1 (7200,4200)
        let doc = build_demo_drawing();
        let opts = CadRenderOptions {
            zoom: 1.0,
            show_region_badges: false,
            ..Default::default()
        };
        let (scale, (cx_w, cy_w)) = view_transform(&doc, 960, 600, &opts);
        let to_s = |wx: f64, wy: f64| {
            (
                (480.0 + (wx - cx_w) * scale) as i32,
                (300.0 - (wy - cy_w) * scale) as i32,
            )
        };
        let has_pixel = |pm: &tiny_skia::Pixmap, c: (i32, i32), pred: fn(u8, u8, u8) -> bool| {
            (-14..=14).any(|dy| {
                (-14..=14).any(|dx| {
                    pm.pixel((c.0 + dx) as u32, (c.1 + dy) as u32)
                        .map(|px| pred(px.red(), px.green(), px.blue()))
                        .unwrap_or(false)
                })
            })
        };
        let is_red = |r: u8, g: u8, b: u8| r > 180 && g < 110 && b < 110;
        let is_gray_ring = |r: u8, g: u8, b: u8| {
            (120..=175).contains(&r)
                && (140..=190).contains(&g)
                && (160..=215).contains(&b)
                && b > r
        };
        let is_teal = |r: u8, g: u8, b: u8| r < 100 && g > 185 && b > 160;
        let (b0, b1) = (to_s(4500.0, 0.0), to_s(7200.0, 4200.0));

        // 排除 #0 + 显示正常标记：#0 红 X+灰圈，#1 青绿小圆点
        let out = std::env::temp_dir().join("gcsp_render_blocks_test.png");
        let excluded: HashSet<usize> = [0].into_iter().collect();
        render_cad_preview_png_with_blocks(&doc, &out, 960, 600, &opts, &excluded, true).unwrap();
        let pm = tiny_skia::Pixmap::load_png(&out).unwrap();
        assert!(has_pixel(&pm, b0, is_red), "excluded red X missing");
        assert!(
            has_pixel(&pm, b0, is_gray_ring),
            "excluded gray ring missing"
        );
        assert!(has_pixel(&pm, b1, is_teal), "normal block marker missing");

        // 只排除、不显示正常标记：红 X 仍在，#1 无小圆点
        render_cad_preview_png_with_blocks(&doc, &out, 960, 600, &opts, &excluded, false).unwrap();
        let pm = tiny_skia::Pixmap::load_png(&out).unwrap();
        assert!(has_pixel(&pm, b0, is_red));
        assert!(!has_pixel(&pm, b1, is_teal));

        // 旧函数签名兼容：不画任何图块标记
        render_cad_preview_png_ex(&doc, &out, 960, 600, &opts).unwrap();
        let pm = tiny_skia::Pixmap::load_png(&out).unwrap();
        assert!(!has_pixel(&pm, b0, is_red));
        assert!(!has_pixel(&pm, b1, is_teal));
        let _ = std::fs::remove_file(&out);
    }

    #[test]
    fn proxy_class_classify_and_warning_text() {
        assert!(is_tangent_like_class("TCH_WALL", "TDbWall", "Tangent"));
        assert!(is_tangent_like_class("TCH_DIMENSION2", "", ""));
        assert!(is_tangent_like_class("SOME", "TDbDoor", ""));
        assert!(is_tangent_like_class("X", "Y", "TArch2014"));
        assert!(!is_tangent_like_class(
            "ACDBDICTIONARYWDFLT",
            "AcDbDictionaryWithDefault",
            "ObjectDBX Classes"
        ));
        assert!(!is_tangent_like_class("WALL", "AcDbLine", ""));

        // 无代理/无实例自定义类 -> 无警告
        assert!(proxy_warning_text(0, 0, &[]).is_none());
        let no_instance = vec![CustomClassInfo {
            record_name: "TCH_WALL".into(),
            instance_count: 0,
            is_tangent_like: true,
            ..Default::default()
        }];
        assert!(proxy_warning_text(0, 0, &no_instance).is_none());
        // 天正类带实例 -> LCZH 警告
        let tangent = vec![CustomClassInfo {
            record_name: "TCH_WALL".into(),
            class_name: "TDbWall".into(),
            application_name: "Tangent".into(),
            instance_count: 36,
            is_entity: true,
            is_tangent_like: true,
        }];
        let w = proxy_warning_text(2, 1, &tangent).unwrap();
        assert!(w.contains("2 个代理实体"), "{w}");
        assert!(w.contains("TCH_WALL×36"), "{w}");
        assert!(w.contains("LCZH") && w.contains("T3"), "{w}");
        // 非天正自定义类 -> 通用指引，不提 LCZH
        let other = vec![CustomClassInfo {
            record_name: "MY_CUSTOM".into(),
            instance_count: 3,
            ..Default::default()
        }];
        let w = proxy_warning_text(0, 0, &other).unwrap();
        assert!(!w.contains("LCZH"), "{w}");

        // 文本扫描整行匹配
        let text =
            "  0\nACAD_PROXY_ENTITY\n  8\nWALL\n  0\nACAD_PROXY_OBJECT\nACAD_PROXY_ENTITY_X\n";
        assert_eq!(scan_dxf_text_for_proxy(text), (1, 1));
    }

    #[test]
    fn load_dxf_with_proxy_entity_and_tangent_class() {
        // 最小 DXF：CLASSES 登记天正墙类 + ENTITIES 一条线 + 一个代理实体
        let text = concat!(
            "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1015\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nCLASSES\n",
            "  0\nCLASS\n  1\nTCH_WALL\n  2\nTDbWall\n  3\nTangent\n 90\n     0\n 91\n    36\n280\n     0\n281\n     1\n",
            "  0\nENDSEC\n",
            "  0\nSECTION\n  2\nTABLES\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nBLOCKS\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nENTITIES\n",
            "  0\nLINE\n  8\nWALL\n 10\n0.0\n 20\n0.0\n 11\n9000.0\n 21\n0.0\n",
            "  0\nACAD_PROXY_ENTITY\n  5\n2A\n330\n1F\n100\nAcDbEntity\n  8\nWALL\n100\nAcDbProxyEntity\n 90\n   498\n 91\n   500\n 92\n     0\n 93\n     0\n 94\n     0\n",
            "  0\nENDSEC\n  0\nEOF\n",
        );
        let path = std::env::temp_dir().join("gcsp_proxy_test.dxf");
        std::fs::write(&path, text).unwrap();
        let doc = load_cad_file(&path).expect("load proxy dxf");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            doc.diagnostics.proxy_entity_count, 1,
            "{:?}",
            doc.diagnostics
        );
        assert_eq!(
            doc.diagnostics.unsupported_count, 0,
            "代理实体单独计数不算 unsupported"
        );
        assert_eq!(doc.diagnostics.custom_classes.len(), 1);
        assert_eq!(doc.diagnostics.custom_classes[0].record_name, "TCH_WALL");
        assert!(doc.diagnostics.custom_classes[0].is_tangent_like);
        let warning = doc
            .diagnostics
            .proxy_warning
            .clone()
            .expect("proxy warning");
        assert!(warning.contains("LCZH"), "{warning}");
        assert!(doc.note.contains("LCZH"), "{}", doc.note);
        let det = doc.proxy_detection();
        assert!(det.has_proxy() && det.tangent_like && det.needs_attention());
        // 待确认队列含代理项
        assert!(
            uncertain_items(&doc)
                .iter()
                .any(|i| i.kind == UncertainKind::ProxyObjects)
        );
        // 诊断可序列化往返（存入 .gcsp 图纸快照）
        let restored = CadDocument::from_json(&doc.to_json().unwrap()).unwrap();
        assert_eq!(restored.diagnostics.proxy_entity_count, 1);
        assert!(restored.diagnostics.proxy_warning.is_some());
    }

    #[test]
    fn old_json_diagnostics_proxy_defaults() {
        // 旧 .gcsp 诊断无代理字段 -> 默认 0/空/None，不误报
        let doc = build_demo_drawing();
        let mut v: serde_json::Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
        let diag = v["diagnostics"].as_object_mut().unwrap();
        for k in [
            "proxy_entity_count",
            "proxy_object_count",
            "custom_classes",
            "proxy_warning",
        ] {
            diag.remove(k);
        }
        let restored = CadDocument::from_json(&v.to_string()).unwrap();
        assert_eq!(restored.diagnostics.proxy_entity_count, 0);
        assert!(restored.diagnostics.custom_classes.is_empty());
        assert!(restored.diagnostics.proxy_warning.is_none());
        assert!(!restored.proxy_detection().needs_attention());
    }

    #[test]
    fn scale_sanity_warnings_cases() {
        // 示例图（9m×4.2m，手动单位，闭合环 <1000m²）-> 无警告
        let doc = build_demo_drawing();
        assert!(
            scale_sanity_warnings(&doc).is_empty(),
            "{:?}",
            scale_sanity_warnings(&doc)
        );

        // 跨度 >500m + 推断单位：两条警告，含数值与校准指引
        let mut doc = build_demo_drawing();
        doc.view_bounds = Some((0.0, 0.0, 600_000.0, 10_000.0)); // 600m × 10m
        doc.unit_source = UnitSource::Inferred;
        let w = scale_sanity_warnings(&doc);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(
            w[0].contains("600.0m") && w[0].contains("两点校准") && w[0].contains("手动设置单位"),
            "{}",
            w[0]
        );
        assert!(
            w[1].contains("推断") && w[1].contains("手动设置单位"),
            "{}",
            w[1]
        );

        // 跨度 <0.5m（米制图纸按 mm 换算的典型症状）
        let mut doc = build_demo_drawing();
        doc.view_bounds = Some((0.0, 0.0, 9.0, 4.2)); // scale=0.001 -> 9mm
        let w = scale_sanity_warnings(&doc);
        assert!(
            w.iter()
                .any(|x| x.contains("0.5m") && x.contains("两点校准")),
            "{w:?}"
        );

        // 闭合环面积 >1000m²：含最大面积与图层
        let mut doc = build_demo_drawing();
        doc.layers
            .get_mut("ROOM")
            .unwrap()
            .closed_regions
            .push(ClosedRegionItem::new(
                "ROOM".into(),
                1_500_000_000.0, // ×0.001² = 1500m²
                160_000.0,
                (0.0, 0.0),
                (0.0, 0.0, 50_000.0, 30_000.0),
            ));
        let w = scale_sanity_warnings(&doc);
        assert!(
            w.iter().any(|x| x.contains("1500.0m²")
                && x.contains("ROOM")
                && x.contains("勿直接计入工程量")),
            "{w:?}"
        );

        // 比例非法
        let mut doc = build_demo_drawing();
        doc.scale = 0.0;
        let w = scale_sanity_warnings(&doc);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("比例异常"), "{}", w[0]);
    }

    #[test]
    fn proxy_warning_with_extraction_text() {
        let tangent = vec![CustomClassInfo {
            record_name: "TCH_WALL".into(),
            class_name: "TDbWall".into(),
            application_name: "Tangent".into(),
            instance_count: 32,
            is_entity: true,
            is_tangent_like: true,
        }];
        // 已提取且无丢失
        let w = proxy_warning_text_with_extraction(32, 0, &tangent, 32, &[]).unwrap();
        assert!(
            w.contains("已提取 32 个代理图形") && w.contains("可计量"),
            "{w}"
        );
        // 已提取但仍丢失
        let lost = vec!["门(TCH_DOOR)".to_string(), "窗(TCH_WINDOW)".to_string()];
        let w = proxy_warning_text_with_extraction(33, 0, &tangent, 30, &lost).unwrap();
        assert!(w.contains("已提取 30 个代理图形可计量"), "{w}");
        assert!(
            w.contains("仍丢失 2 类构件") && w.contains("门(TCH_DOOR)"),
            "{w}"
        );
        assert!(w.contains("LCZH"), "{w}");
        // 未提取 + 丢失清单
        let lost = vec!["墙体(TCH_WALL)".to_string()];
        let w = proxy_warning_text_with_extraction(32, 1, &tangent, 0, &lost).unwrap();
        assert!(w.contains("仍丢失 1 类构件（墙体(TCH_WALL)）"), "{w}");
        assert!(w.contains("LCZH"), "{w}");
        // 无代理无提取 -> None
        assert!(proxy_warning_text_with_extraction(0, 0, &[], 0, &[]).is_none());
    }

    #[test]
    fn load_dxf_proxy_graphics_extracted() {
        // DXF 代理实体带 310 代理图形（闭合矩形 type-6 + 文字）：
        // 应提取为可计量多段线/文字，诊断记提取数、无丢失类型
        use acadrust::entities::{ProxyGraphicRecord, ProxyGraphics, ProxyUnicodeText};
        use acadrust::types::Vector3;
        let mut payload = (5u32).to_le_bytes().to_vec();
        for (x, y) in [
            (0.0f64, 0.0f64),
            (4000.0, 0.0),
            (4000.0, 3000.0),
            (0.0, 3000.0),
            (0.0, 0.0),
        ] {
            payload.extend_from_slice(&x.to_le_bytes());
            payload.extend_from_slice(&y.to_le_bytes());
            payload.extend_from_slice(&0.0f64.to_le_bytes());
        }
        let graphics = ProxyGraphics {
            records: vec![
                ProxyGraphicRecord::Unknown {
                    record_type: 6,
                    data: payload,
                },
                ProxyGraphicRecord::UnicodeText(ProxyUnicodeText {
                    position: Vector3::new(100.0, 100.0, 0.0),
                    normal: Vector3::new(0.0, 0.0, 1.0),
                    direction: Vector3::new(1.0, 0.0, 0.0),
                    height: 250.0,
                    width_factor: 0.8,
                    oblique_angle: 0.0,
                    text: "墙体".into(),
                }),
            ],
        };
        let bytes = graphics.encode().expect("encode proxy graphics");
        let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
        let text = format!(
            concat!(
                "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1015\n  0\nENDSEC\n",
                "  0\nSECTION\n  2\nCLASSES\n",
                "  0\nCLASS\n  1\nTCH_WALL\n  2\nTDbWall\n  3\nTangent\n 90\n     0\n 91\n     1\n280\n     0\n281\n     1\n",
                "  0\nENDSEC\n",
                "  0\nSECTION\n  2\nTABLES\n  0\nENDSEC\n",
                "  0\nSECTION\n  2\nBLOCKS\n  0\nENDSEC\n",
                "  0\nSECTION\n  2\nENTITIES\n",
                "  0\nACAD_PROXY_ENTITY\n  5\n2A\n330\n1F\n100\nAcDbEntity\n  8\nWALL\n100\nAcDbProxyEntity\n 90\n   498\n 91\n   500\n 92\n{size}\n310\n{hex}\n 93\n     0\n 94\n     0\n",
                "  0\nENDSEC\n  0\nEOF\n",
            ),
            size = bytes.len(),
            hex = hex,
        );
        let path = std::env::temp_dir().join("gcsp_proxy_graphics_test.dxf");
        std::fs::write(&path, text).unwrap();
        let doc = load_cad_file(&path).expect("load proxy graphics dxf");
        let _ = std::fs::remove_file(&path);
        assert_eq!(doc.diagnostics.proxy_entity_count, 1);
        assert_eq!(
            doc.diagnostics.proxy_extracted_count, 2,
            "{:?}",
            doc.diagnostics
        );
        assert!(
            doc.diagnostics.proxy_lost_types.is_empty(),
            "{:?}",
            doc.diagnostics.proxy_lost_types
        );
        let warning = doc.diagnostics.proxy_warning.clone().expect("warning");
        assert!(warning.contains("已提取 2 个代理图形"), "{warning}");
        // 提取多段线在 WALL-代理提取 层、闭合、面积 12m²（4m×3m，mm 图纸）
        let stat = &doc.layers["WALL-代理提取"];
        assert_eq!(stat.closed_regions.len(), 1);
        assert!((stat.closed_regions[0].area_raw - 12_000_000.0).abs() < 1e-6);
        assert!(doc.primitives.iter().any(|p| matches!(
            p,
            CadPrimitive::Polyline { layer, closed: true, .. } if layer == "WALL-代理提取"
        )));
        assert!(
            doc.text_items
                .iter()
                .any(|t| t.text == "墙体" && t.layer == "WALL-代理提取")
        );
        let det = doc.proxy_detection();
        assert_eq!(det.proxy_extracted_count, 2);
        assert!(det.proxy_lost_types.is_empty());
    }

    #[test]
    fn dwg_proxy_graphics_injected_as_standard_entities() {
        // acadrust 文档：一个带 graphic_data 的天正墙（应注入 LWPOLYLINE）
        // + 一个无 graphic_data 的天正门（记丢失类型）
        use acadrust::entities::{
            EntityCommon, EntityType as AcadEntityType, ExtendedEntity, ExtendedEntityData,
            ProxyGraphicRecord, ProxyGraphics, RegisteredClassEntityData,
        };
        let mut payload = (5u32).to_le_bytes().to_vec();
        for (x, y) in [
            (0.0f64, 0.0f64),
            (3600.0, 0.0),
            (3600.0, 240.0),
            (0.0, 240.0),
            (0.0, 0.0),
        ] {
            payload.extend_from_slice(&x.to_le_bytes());
            payload.extend_from_slice(&y.to_le_bytes());
            payload.extend_from_slice(&0.0f64.to_le_bytes());
        }
        let graphics = ProxyGraphics {
            records: vec![ProxyGraphicRecord::Unknown {
                record_type: 6,
                data: payload,
            }],
        };
        let make_custom = |name: &str, layer: &str, graphic: Option<Vec<u8>>| {
            let mut common = EntityCommon::new();
            common.layer = layer.to_string();
            common.graphic_data = graphic;
            AcadEntityType::Extended(Box::new(ExtendedEntity {
                common,
                data: ExtendedEntityData::RegisteredClass(RegisteredClassEntityData {
                    dxf_name: name.to_string(),
                    cpp_class_name: String::new(),
                    properties: Vec::new(),
                    payload: acadrust::objects::ProxyPayload::from_bytes(&[]),
                    object_ids: Vec::new(),
                }),
            }))
        };
        let mut doc = acadrust::CadDocument::new();
        doc.add_entity(make_custom("TCH_WALL", "WALL", graphics.encode()))
            .unwrap();
        doc.add_entity(make_custom("TCH_DOOR", "DOOR", None))
            .unwrap();
        let sidecar = extract_and_inject_proxy_graphics(&mut doc);
        assert_eq!(sidecar.extracted_count, 1);
        assert_eq!(sidecar.extracted_entities, 1);
        assert_eq!(sidecar.lost_entities, 1);
        assert_eq!(sidecar.lost_types, vec!["门(TCH_DOOR)".to_string()]);
        let injected: Vec<_> = doc
            .entities()
            .filter_map(|e| match e {
                AcadEntityType::LwPolyline(pl) => Some(pl),
                _ => None,
            })
            .collect();
        assert_eq!(injected.len(), 1);
        assert_eq!(injected[0].common.layer, "WALL-代理提取");
        assert!(injected[0].is_closed);
        assert_eq!(injected[0].vertices.len(), 4);
    }

    #[test]
    fn old_json_proxy_extraction_defaults() {
        // 旧 .gcsp 诊断无提取字段 -> 默认 0/空
        let doc = build_demo_drawing();
        let mut v: serde_json::Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
        let diag = v["diagnostics"].as_object_mut().unwrap();
        diag.remove("proxy_extracted_count");
        diag.remove("proxy_lost_types");
        let restored = CadDocument::from_json(&v.to_string()).unwrap();
        assert_eq!(restored.diagnostics.proxy_extracted_count, 0);
        assert!(restored.diagnostics.proxy_lost_types.is_empty());
    }

    #[test]
    fn uncertain_queue_demo_and_synthetic() {
        // 示例图：单位手动已确认；ROOM 未分类应提示，其余不应误报
        let doc = build_demo_drawing();
        let items = doc.uncertain_items();
        assert!(
            items.iter().all(|i| i.kind != UncertainKind::UnitInferred),
            "{items:?}"
        );
        let uncls: Vec<_> = items
            .iter()
            .filter(|i| i.kind == UncertainKind::UnclassifiedLayer)
            .collect();
        assert_eq!(uncls.len(), 1);
        assert_eq!(uncls[0].layer.as_deref(), Some("ROOM"));
        assert!(uncls[0].center.is_some() && uncls[0].bounds.is_some());

        // 合成：推断单位 + 近闭合未闭合 + 不支持实体 + 非计量层含闭合环 + 极小环
        let mut doc = build_demo_drawing();
        doc.unit_source = UnitSource::Inferred;
        doc.diagnostics.unsupported_count = 3;
        doc.primitives.push(CadPrimitive::Polyline {
            layer: "WALL".into(),
            pts: vec![
                (0.0, 5000.0),
                (3000.0, 5000.0),
                (3000.0, 8000.0),
                (5.0, 5000.0),
            ],
            closed: false,
            color_idx: 7,
            block_instance: None,
        });
        doc.layers
            .get_mut("NOTE_文字说明")
            .unwrap()
            .closed_regions
            .push(ClosedRegionItem::new(
                "NOTE_文字说明".into(),
                100.0,
                40.0,
                (10.0, 10.0),
                (0.0, 0.0, 10.0, 10.0),
            ));
        let items = uncertain_items(&doc);
        let kinds: Vec<UncertainKind> = items.iter().map(|i| i.kind).collect();
        assert_eq!(kinds[0], UncertainKind::UnitInferred); // 单位排最前
        for k in [
            UncertainKind::UnsupportedEntities,
            UncertainKind::UnclosedRing,
            UncertainKind::NonQuantifiableWithGeometry,
            UncertainKind::TinyClosedRegion,
        ] {
            assert!(kinds.contains(&k), "missing {k:?} in {items:?}");
        }
        let unclosed = items
            .iter()
            .find(|i| i.kind == UncertainKind::UnclosedRing)
            .unwrap();
        assert_eq!(
            (unclosed.layer.as_deref(), unclosed.count),
            (Some("WALL"), 1)
        );
        assert!(unclosed.center.is_some());
    }

    #[test]
    fn clean_cad_text_mtext_codes() {
        assert_eq!(clean_cad_text("2%%C25"), "2Φ25");
        assert_eq!(
            clean_cad_text("{\\fSimSun|b0|i0;KL1(2) 300×600}"),
            "KL1(2) 300×600"
        );
        assert_eq!(clean_cad_text("第一行\\P第二行"), "第一行\n第二行");
        assert_eq!(
            clean_cad_text("{\\C1;\\H2.5x;Φ8@100/200(2)}"),
            "Φ8@100/200(2)"
        );
        assert_eq!(clean_cad_text("\\U+03A68@100"), "Φ8@100");
        // UTF-8 被 1252 误读的乱码修复；真 Latin1 不误伤
        assert_eq!(clean_cad_text("300Ã—600"), "300×600");
        assert_eq!(clean_cad_text("café"), "café");
    }

    #[test]
    fn dxf_text_mtext_import_and_rebar() {
        // 手写 DXF：LINE + TEXT(2%%C25) + MTEXT(带格式码的集中标注)
        let dxf = concat!(
            "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1015\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nTABLES\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nBLOCKS\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nENTITIES\n",
            "  0\nLINE\n  8\nWALL\n 10\n0.0\n 20\n0.0\n 11\n9000.0\n 21\n0.0\n",
            "  0\nTEXT\n  8\nREBAR\n 10\n100.0\n 20\n200.0\n 40\n300.0\n  1\n2%%C25\n",
            "  0\nMTEXT\n  8\nREBAR\n 10\n500.0\n 20\n600.0\n 40\n300.0\n 41\n0.0\n 71\n1\n 72\n1\n",
            "  1\n{\\fSimSun;KL1(2) 300×600}\\PΦ8@100/200(2)\n",
            "  0\nENDSEC\n  0\nEOF\n",
        );
        let path = std::env::temp_dir().join("gcsp_text_import_test.dxf");
        std::fs::write(&path, dxf).unwrap();
        let doc = load_cad_file(&path).expect("load dxf with text");
        let _ = std::fs::remove_file(&path);
        assert_eq!(doc.diagnostics.text_count, 2);
        assert_eq!(doc.text_items.len(), 2, "{:?}", doc.text_items);
        assert_eq!(doc.text_items[0].text, "2Φ25");
        assert_eq!((doc.text_items[0].x, doc.text_items[0].y), (100.0, 200.0));
        assert_eq!(doc.text_items[0].layer, "REBAR");
        assert!(
            doc.text_items[1].text.contains("KL1(2) 300×600"),
            "{:?}",
            doc.text_items[1]
        );
        assert!(doc.text_items[1].text.contains("Φ8@100/200(2)"));
        assert_eq!((doc.text_items[1].x, doc.text_items[1].y), (500.0, 600.0));
        // 文字可直接喂平法解析：纵筋 + 构件截面 + 箍筋
        let anns = parse_rebar_annotations(&doc.text_items);
        assert_eq!(anns.len(), 3, "{anns:?}");
        assert_eq!(anns[0].kind, RebarKind::Longitudinal);
        assert_eq!(anns[1].kind, RebarKind::MemberSection);
        assert_eq!(anns[2].kind, RebarKind::Stirrup);
        // 序列化往返保留文字
        let restored = CadDocument::from_json(&doc.to_json().unwrap()).unwrap();
        assert_eq!(restored.text_items, doc.text_items);
    }

    #[test]
    fn dxf_gbk_and_utf8_chinese_layer_and_text() {
        // beta.29 A7：同一中文图纸分别以 GBK / UTF-8 写盘，导入后
        // 图层名与文字都必须是真中文（旧版 dxf 默认 WINDOWS_1252
        // 解成乱码，剪力墙分类与房名全失效）
        let dxf = concat!(
            "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1015\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nTABLES\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nBLOCKS\n  0\nENDSEC\n",
            "  0\nSECTION\n  2\nENTITIES\n",
            "  0\nLINE\n  8\n剪力墙\n 10\n0.0\n 20\n0.0\n 11\n9000.0\n 21\n0.0\n",
            "  0\nTEXT\n  8\n文字\n 10\n100.0\n 20\n200.0\n 40\n300.0\n  1\n客厅\n",
            "  0\nENDSEC\n  0\nEOF\n",
        );
        assert_eq!(detect_dxf_encoding(dxf.as_bytes()), encoding_rs::UTF_8);
        assert_eq!(detect_dxf_encoding(b"plain ascii"), encoding_rs::UTF_8);
        let (gbk_bytes, _, had_errors) = encoding_rs::GBK.encode(dxf);
        assert!(!had_errors);
        assert_eq!(detect_dxf_encoding(&gbk_bytes), encoding_rs::GBK);
        for (name, bytes) in [
            ("gcsp_gbk_test.dxf", gbk_bytes.into_owned()),
            ("gcsp_utf8_test.dxf", dxf.as_bytes().to_vec()),
        ] {
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, &bytes).unwrap();
            let doc = load_cad_file(&path).expect("load chinese dxf");
            let _ = std::fs::remove_file(&path);
            assert!(
                doc.primitives.iter().any(|p| p.layer() == "剪力墙"),
                "{name}: {:?}",
                doc.primitives
            );
            assert_eq!(
                classify_layer_category("剪力墙"),
                ComponentCategory::ConcreteWall
            );
            assert!(
                doc.text_items
                    .iter()
                    .any(|t| t.text == "客厅" && t.layer == "文字"),
                "{name}: {:?}",
                doc.text_items
            );
        }
    }

    #[test]
    fn old_json_text_items_default_and_demo_rebar() {
        // 旧工程无 text_items 字段 -> 默认空
        let doc = build_demo_drawing();
        let mut v: serde_json::Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("text_items");
        let restored = CadDocument::from_json(&v.to_string()).unwrap();
        assert!(restored.text_items.is_empty());
        // demo 平法文字可解析出 5 条标注
        assert_eq!(doc.text_items.len(), 5);
        let anns = parse_rebar_annotations(&doc.text_items);
        assert_eq!(anns.len(), 5, "{anns:?}");
        assert!(anns.iter().any(|a| a.member.as_deref() == Some("KL1")));
        assert!(anns.iter().any(|a| a.kind == RebarKind::Stirrup));
    }

    #[test]
    fn image_import_png_jpg_underlay_and_manual_render() {
        // 上红下蓝 80x60 测试图：PNG/JPG 均应内嵌为底图（像素坐标系）
        let mut img = image::RgbImage::new(80, 60);
        for (_x, y, px) in img.enumerate_pixels_mut() {
            *px = if y < 30 {
                image::Rgb([230, 30, 30])
            } else {
                image::Rgb([30, 30, 230])
            };
        }
        let dyn_img = image::DynamicImage::ImageRgb8(img);
        for (name, format) in [
            ("gcsp_underlay_test.png", image::ImageFormat::Png),
            ("gcsp_underlay_test.jpg", image::ImageFormat::Jpeg),
        ] {
            let path = std::env::temp_dir().join(name);
            dyn_img.save_with_format(&path, format).unwrap();
            let doc = load_cad_file(&path).expect("load image drawing");
            let _ = std::fs::remove_file(&path);
            assert!(doc.primitives.is_empty());
            let underlay = doc.underlay.as_ref().expect("underlay present");
            assert_eq!((underlay.width_px, underlay.height_px), (80, 60));
            assert_eq!(underlay.bounds, (0.0, 0.0, 80.0, 60.0));
            assert_eq!(doc.bounds, underlay.bounds);
            assert_eq!(doc.effective_view_bounds(), underlay.bounds);
            assert_eq!(
                (doc.scale, doc.unit_label.as_str(), doc.unit_source),
                (1.0, "未校准", UnitSource::Inferred)
            );
            assert_eq!(
                doc.layers[UNDERLAY_LAYER_NAME].semantic,
                LayerSemantic::NonQuantifiable
            );
            assert!(
                doc.note.contains("两点校准") && doc.note.contains("OCR"),
                "{}",
                doc.note
            );
            // 内嵌统一为 PNG
            assert_eq!(&underlay.png_bytes().unwrap()[..4], b"\x89PNG");

            // 渲染：底图方向正确（上红下蓝）+ 描面积闭合标记可见
            let out = std::env::temp_dir().join("gcsp_underlay_render_test.png");
            let opts = CadRenderOptions {
                zoom: 1.0,
                manual_points: vec![(10.0, 10.0), (70.0, 10.0), (70.0, 50.0), (10.0, 50.0)],
                manual_closed: true,
                ..Default::default()
            };
            render_cad_preview_png_ex(&doc, &out, 400, 300, &opts).unwrap();
            let pm = tiny_skia::Pixmap::decode_png(&std::fs::read(&out).unwrap()).unwrap();
            // beta.23 边距等比后描量多边形覆盖中心，取多边形外底图区采样
            let top = pm.pixel(25, 60).unwrap();
            let bottom = pm.pixel(25, 240).unwrap();
            assert!(
                top.red() > 150 && top.blue() < 110,
                "top should be red: {top:?}"
            );
            assert!(
                bottom.blue() > 150 && bottom.red() < 110,
                "bottom should be blue: {bottom:?}"
            );
            let has_manual_green = (0..pm.height()).any(|y| {
                (0..pm.width()).any(|x| {
                    pm.pixel(x, y)
                        .map(|px| px.green() > 190 && px.red() < 140)
                        .unwrap_or(false)
                })
            });
            assert!(has_manual_green, "manual points overlay not drawn");
            // 无描点渲染应与有描点不同（像素变化）
            let out2 = std::env::temp_dir().join("gcsp_underlay_render_plain_test.png");
            render_cad_preview_png_ex(
                &doc,
                &out2,
                400,
                300,
                &CadRenderOptions {
                    zoom: 1.0,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_ne!(std::fs::read(&out).unwrap(), std::fs::read(&out2).unwrap());
            // 隐藏底图图层后不再绘制底图
            let mut hidden = doc.clone();
            hidden.layers.get_mut(UNDERLAY_LAYER_NAME).unwrap().visible = false;
            render_cad_preview_png_ex(
                &hidden,
                &out2,
                400,
                300,
                &CadRenderOptions {
                    zoom: 1.0,
                    ..Default::default()
                },
            )
            .unwrap();
            let pm2 = tiny_skia::Pixmap::decode_png(&std::fs::read(&out2).unwrap()).unwrap();
            assert!(pm2.pixel(200, 60).unwrap().red() < 80);
            let _ = std::fs::remove_file(&out);
            let _ = std::fs::remove_file(&out2);
        }
    }

    #[test]
    fn image_import_rejects_oversize_and_bad_file() {
        // 超 30MB（稀疏文件，只查元数据即报错）
        let path = std::env::temp_dir().join("gcsp_underlay_huge_test.png");
        let f = std::fs::File::create(&path).unwrap();
        f.set_len(MAX_IMAGE_FILE_BYTES + 1).unwrap();
        drop(f);
        let err = load_cad_file(&path).expect_err("oversize must error");
        let _ = std::fs::remove_file(&path);
        assert!(err.contains("过大"), "{err}");
        // 损坏图片
        let path = std::env::temp_dir().join("gcsp_underlay_bad_test.png");
        std::fs::write(&path, b"not a png").unwrap();
        let err = load_cad_file(&path).expect_err("bad png must error");
        let _ = std::fs::remove_file(&path);
        assert!(err.contains("图片"), "{err}");
        // 不支持扩展名
        let path = std::env::temp_dir().join("gcsp_underlay_test.gif");
        std::fs::write(&path, b"GIF89a").unwrap();
        let err = load_cad_file(&path).expect_err("gif must error");
        let _ = std::fs::remove_file(&path);
        assert!(err.contains("仅支持"), "{err}");
    }

    #[test]
    fn underlay_old_json_compat_and_roundtrip() {
        // 旧工程 JSON 无 underlay 字段 -> None，其余照常恢复
        let doc = build_demo_drawing();
        let mut v: serde_json::Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("underlay");
        let restored = CadDocument::from_json(&v.to_string()).unwrap();
        assert!(restored.underlay.is_none());
        assert_eq!(restored.primitives.len(), doc.primitives.len());
        // 带底图往返不丢失
        let mut doc = build_demo_drawing();
        let (b64, w, h) = crate::underlay::dynamic_to_png_base64(&image::DynamicImage::ImageRgb8(
            image::RgbImage::from_pixel(4, 3, image::Rgb([10, 20, 30])),
        ))
        .unwrap();
        doc.underlay = Some(UnderlayImage {
            png_base64: b64,
            width_px: w,
            height_px: h,
            bounds: (0.0, 0.0, 9000.0, 4200.0),
        });
        let restored = CadDocument::from_json(&doc.to_json().unwrap()).unwrap();
        assert_eq!(restored.underlay, doc.underlay);
    }
}
