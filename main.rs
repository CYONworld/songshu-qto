#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ocr;
mod tray;

use gcsp_cad::{
    AssignKind, BadgeMode, BlockCount, CadDocument, CadPrimitive, CadRenderOptions, CadTextItem,
    ComponentCategory, DrawingUnit, GeoCandidate, GeoKind, HighlightSegment, ImportDiagnostics,
    LayerAssignment, LayerSemantic, LayerStat, RebarAnnotation, RebarKind, SheetDedupInfo,
    SheetKind, SheetScope, SheetScopeSource, UncertainItem, UnitSource, WallMaterialClass,
    WallSegment, apply_suspicious_wall_defaults, block_indices_near, build_demo_drawing,
    build_wall_network, category_summaries, check_room_coverage as cad_check_room_coverage,
    classify_layer_category, classify_sheet_kind, closed_region_refs, count_blocks,
    count_tie_column_labels, detect_geometry_candidates_assigned, detect_room_faces,
    detect_sheet_frames, duplicate_sheet_groups, filter_doc_to_scope,
    is_structural_reference_layer, is_suspicious_wall_layer, layer_bounds, load_cad_file,
    load_cad_file_typed, measure_closed_area_at, measure_distance, nearest_closed_region,
    pad_bounds, parse_rebar_annotations, preselect_assignments, rebar_unit_weight_kg_per_m,
    region_global_number, render_cad_preview_png_with_blocks, scale_sanity_warnings,
    screen_to_world, snap_point, storey_height_texts, uncertain_items, unclaimed_wall_primitives,
    view_transform,
};
use gcsp_core::auto_takeoff::WallMaterial;
use gcsp_core::fill::{FillColumn, fill_values_for};
use gcsp_core::formula::{apply_completion, formula_completions};
use gcsp_core::table_layout::{
    COL_DRAG_MAX_W, COL_DRAG_MIN_W, COL_POS_MAX_W, COL_POS_MIN_W, TABLE_SCROLL_RESERVE,
    table_col_boundaries, table_col_widths, table_total_width,
};
use gcsp_core::templates::{
    DIVISION_OPTIONS, WizardKind, build_custom_project, parse_params_from_formula,
};
use gcsp_core::{
    AutoBeamInput, AutoColumnInput, AutoDeductionKind, AutoDoorWindowInput, AutoRoomInput,
    AutoTakeoffInput, AutoTakeoffParams, AutoTieColumnInput, AutoWallInput, CalcRow,
    CustomTemplate, DoorWindowKind, EvalRowOutput, Issue, LayerAssignmentRecord,
    ManualDeductionKind, MappingRule, MeasureKind, MeasurementDiff, MeasurementRecord, ProjectDoc,
    ProjectParameter, ReviewStatus, RoomLinkInput, RowKind, SavedCadDrawing, SheetScopeRecord,
    Specialty, StoreyHeightEntry, SummaryDimension, SummaryEntry, WallDeductionOptions,
    WallSegmentRecord, apply_auto_takeoff, apply_measurement_diff, auto_takeoff_mark_prefix,
    build_room_rows, build_wall_deduction_formula, building_tag_in_text, builtin_constants,
    check_manual_deduction_overlap, check_project, check_room_coverage as core_check_room_coverage,
    distribute_column_overlap_deduction_by_length, evaluate_tree, filter_visible_rows,
    match_door_window_schedule, parameter_vars, parse_door_window_schedule_entries,
    parse_floor_label, parse_storey_height_table, seg_formula_halve_deductions,
    seg_formula_height_expr, seg_formula_set_height_expr, seg_formula_set_manual_deduction,
    seg_formula_set_thickness, storey_height_candidates_for_floor, summarize, validate_mapping,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tray::{AppSettings, DragTickResult};
use windows_reactor::*;

/// 单位下拉常用工程量单位（beta.36 补全、beta.37 按计量/计数/
/// 综合单位示例补件/眼/扇/盏）：墙/柱/梁按 m³、
/// 抹灰/模板按 m²、门窗按规格以樘计量排最前，其余按长度/重量/
/// 计数/人工机械常用序。平方米/立方米为文字写法与 m²/m³ 并存
/// （清单习惯不同），汇总按单位文本分组不混加。
const UNIT_OPTIONS: [&str; 37] = [
    "m³",
    "m²",
    "樘",
    "m",
    "t",
    "kg",
    "个",
    "件",
    "套",
    "组",
    "根",
    "项",
    "台",
    "延米",
    "mm",
    "cm",
    "L",
    "㎡·天",
    "工日",
    "班",
    "处",
    "座",
    "孔",
    "眼",
    "扇",
    "盏",
    "榀",
    "块",
    "片",
    "张",
    "条",
    "道",
    "平方米",
    "立方米",
    "次",
    "间",
    "卷",
];
fn fmt_qty(v: f64, d: u8) -> String {
    format!("{v:.*}", d as usize)
}

/// 计算书行高下限/上限：12.5pt 单行文字 + 编辑框最小可用高。
/// 低于下限时内容会被压缩溢出到相邻行（视频问题），故所有入口统一钳制。
const MIN_ROW_H: f64 = 34.0;
const MAX_ROW_H: f64 = 56.0;

/// 汇总页分页大小：只构建当前页 View，减少整树重建节点数。
/// windows-reactor 0.101 的 ListView items 为 eager 构建（无 virtual_source），
/// ItemsRepeater 虽有 VirtualSource，但需独立有界滚动视口，与汇总页
/// 外层 ScrollViewer+卡片分组结构冲突，故用分页方案。
const SUMMARY_PAGE_SIZE: usize = 60;
/// beta.8 计算书表格窗口化：每页只构建 80 行 View（此前全行构建，
/// 大工程整树重建是拖拽分隔条卡顿主因之一）
const TABLE_PAGE_SIZE: usize = 80;

/// 十一列列名（显示列序），状态提示/填充说明共用。
const TABLE_COL_NAMES: [&str; 11] = [
    "编号",
    "项目名称",
    "部位",
    "计算公式",
    "件数",
    "单位",
    "工程量",
    "引用",
    "来源",
    "状态",
    "备注",
];

/// beta.7 可下拉填充的列 pos → core FillColumn（白名单在 core：
/// 编号/工程量/引用/来源/状态无变体即禁止填充，无填充柄、
/// 点击只选行）。
fn fill_column_of(pos: u8) -> Option<FillColumn> {
    FillColumn::from_table_pos(pos as usize)
}

/// 填充白名单读：只读目标单列字段（公式原样、引用不调）。
fn fill_cell_value(row: &CalcRow, pos: u8) -> String {
    match pos {
        // beta.9 pos1=项目名称 pos2=部位
        1 => row.name.clone(),
        2 => row.location.clone(),
        3 => row.formula.clone(),
        4 => row.count_expr.clone(),
        5 => row.unit.clone(),
        10 => row.note.clone(),
        _ => String::new(),
    }
}

/// 填充白名单写：只写目标单列字段，绝不动行层级/列结构/其他
/// 字段；填公式/件数/单位后目标行回待核对（状态本身不填充，
/// manual_override 一并清，否则 effective 状态仍显手动覆盖）。
fn fill_cell_write(row: &mut CalcRow, pos: u8, value: String) {
    match pos {
        1 => row.name = value,
        2 => row.location = value,
        3 => row.formula = value,
        4 => row.count_expr = value,
        5 => row.unit = value,
        10 => row.note = value,
        _ => return,
    }
    if matches!(pos, 3 | 4 | 5) {
        row.review_status = ReviewStatus::Pending;
        row.manual_override = false;
    }
}

/// beta.23 渲染根治：滚轮停稳判定 300ms（连续事件重置计时），
/// 期间绝不全量重绘，只变换已有位图（Border composition scale/
/// translation，不触发布局）；预览位图低清 640x400 快速版，
/// 全量渲染在后台线程双缓冲换帧，UI 线程不阻塞、不闪空白。
const CAD_SETTLE_MS: u64 = 300;
/// beta.25 缩放上下限统一（滚轮/键盘/按钮/cad 层一致）：到限停止，
/// 不再无限放大。相对选定分幅/定位范围的倍率。
const CAD_ZOOM_MIN: f64 = 0.2;
const CAD_ZOOM_MAX: f64 = 20.0;
/// beta.26 残余闪烁治理：停稳帧渲染 1280x800 + 抗锯齿（旧 640x400
/// fast_preview 关抗锯齿，位图预览 GPU 平滑缩放与停稳帧锯齿/线宽
/// 差异大，换帧明显跳变）。渲染在后台线程，交互中不渲染，
/// 成本只落在停稳后单次换帧。
const CAD_PREVIEW_W: u32 = 1280; // 高随画布宽高比（beta.37 上下填满）
/// tray 中键平移活跃窗口：最近一次中键增量后此时间内视为交互中，
/// 期间绝不全量渲染/换帧（旧版 tray 路径不设 cad_middle_drag，
/// 拖拽中光标稍停一帧即触发全量渲染并中途换帧闪烁）。
const CAD_MIDDLE_ACTIVE_MS: u64 = 280;
/// 双缓冲后帧 ImageOpened 超时兜底：事件丢失时到期强制翻帧，
/// 避免新帧永远藏在后缓冲不显示。
const CAD_FRAME_OPEN_TIMEOUT_MS: u64 = 1500;

/// 双缓冲预览帧：PNG 字节 + 渲染时的视图快照 (960 空间 scale, 中心)。
/// 显示变换由「当前逻辑视图 vs 帧视图」现算仿射，任何时刻几何
/// 精确对齐，换帧不清变换、不跳位。
struct CadFrame {
    seq: u64,
    bytes: std::sync::Arc<[u8]>,
    view: (f64, (f64, f64)),
    staged_at: Instant,
}
/// 后台渲染结果队列：(序号, 结果路径/错误)。轮询线程发现结果后
/// 唤醒 UI 换帧；旧帧在新帧显示后才删除（双缓冲）。
static CAD_RENDER_RESULT: Mutex<Option<(u64, Result<PathBuf, String>)>> = Mutex::new(None);

/// 小屏适配阈值（DIP）：1366x768@125% 逻辑约 1093x614，低于此宽进入
/// 窄屏派生布局（自动折叠常用常量区/公式模板区、列宽按比例压缩、
/// 工具栏文案缩短、画布宽按可用空间收缩）。只派生 effective 值，
/// 绝不改写用户 settings；窗口拉宽后自动恢复用户设置。
const NARROW_W_DIP: f64 = 1180.0;

/// 常用工程参数预设 (参数名, 默认值, 单位, 说明)。
/// 参数存入 core 的 `ProjectDoc.parameters`（层高/墙厚/保温系数等），
/// evaluate_tree 注入变量表，公式直接引用参数名，改值全工程联动。
const PARAM_PRESETS: [(&str, &str, &str, &str); 6] = [
    ("层高", "3.0", "m", "墙/柱计算高度，按楼层实际改"),
    ("净高", "2.8", "m", "房间墙面/涂料计算净高"),
    ("墙厚", "0.24", "m", "砌体墙厚（240 墙）"),
    ("保温系数", "1.033", "-", "管道绝热规范系数"),
    ("踢脚高", "0.15", "m", "踢脚线高度"),
    ("门宽", "0.9", "m", "房间踢脚/墙面扣门洞用"),
];

/// beta.27 分幅楼层：单层或区间（如六至十一层平面图一幅代表多层）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScopeFloor {
    Single(i32),
    Range(i32, i32),
}

impl ScopeFloor {
    /// 该楼层提及代表的层数：单层 1，区间 X至Y 为 Y-X+1
    /// （跨 0 的区间如地下1层至2层无 0 层，层数 = Y-X）。
    fn floor_count(self) -> u32 {
        match self {
            ScopeFloor::Single(_) => 1,
            ScopeFloor::Range(a, b) => {
                let n = if a < 0 && b > 0 { b - a } else { b - a + 1 };
                n.clamp(1, 200) as u32
            }
        }
    }
    fn label(self) -> String {
        match self {
            ScopeFloor::Single(f) if f < 0 => format!("地下{}层", -f),
            ScopeFloor::Single(f) => format!("{f}F"),
            ScopeFloor::Range(a, b) => format!("{a}-{b}F"),
        }
    }
}

/// 分幅固定标识（beta.29 A2 scope_tag）：分幅名 + bounds/名称的
/// FNV-1a 哈希，不用分幅序号——增删/重排其他分幅、改楼层/层高/
/// 层数都不变，同一幅重复算量时 core 按此 tag 只清本幅旧行、
/// 与其他分幅互不删。bounds 按 0.1 图纸单位取整入哈希，框选
/// 微调到亚毫米级不换 tag。tag 不得含 〔〕/换行（core 约定）。
fn scope_tag_for(scope: &SheetScope) -> String {
    let name: String = scope
        .name
        .chars()
        .filter(|c| !matches!(c, '〔' | '〕' | '\n' | '\r'))
        .collect();
    let name = name.trim();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(name.as_bytes());
    for v in [
        scope.bounds.0,
        scope.bounds.1,
        scope.bounds.2,
        scope.bounds.3,
    ] {
        mix(&((v * 10.0).round() as i64).to_le_bytes());
    }
    format!("{name}#{:08x}", (hash >> 32) as u32 ^ hash as u32)
}

/// 墙材质判定（beta.29 A3）：图层指认为「混凝土墙」时传
/// Concrete（剪力墙/混凝土墙不进砌体分部）。已确认指认优先
/// （用户把剪力墙层改指认为普通墙体时以确认为准，与 cad
/// GeoCandidate.is_concrete_wall 回写口径一致）；无确认指认时
/// 按图层类别预判（混凝土墙类图层名，如剪力墙/SHEAR，与 cad
/// 候选预判同一口径）；其余 Masonry。
fn wall_material_for_layer(layer: &str, assignments: &[LayerAssignment]) -> WallMaterial {
    if let Some(a) = assignments
        .iter()
        .find(|a| !a.is_block && a.confirmed && a.name == layer)
    {
        return if a.kind == AssignKind::ConcreteWall {
            WallMaterial::Concrete
        } else {
            WallMaterial::Masonry
        };
    }
    // beta.34 A6：S- 结构参照墙不按砌体计（默认待指认不勾；
    // 用户手动勾选但未指认时按混凝土墙计，确认指认优先于此）
    if is_structural_reference_layer(layer)
        || classify_layer_category(layer) == ComponentCategory::ConcreteWall
    {
        WallMaterial::Concrete
    } else {
        WallMaterial::Masonry
    }
}

/// beta.5 识别列表墙段材质分组（砌体/混凝土剪力/待指认/
/// 已排除）：基于现有候选字段（is_concrete_wall/图层分类/
/// 可疑层/S-结构参照）+ 已确认图层指认判定，计数即各组
/// 真实段数。候选带后端 material_basis 时直接用之；无
/// 依据的旧候选才由图层 + 墙厚现生成。返回
/// (组序, 组名, 依据)。口径与 wall_material_for_layer 一致：
/// 已确认指认优先；S-/可疑/非墙类图层未指认 = 待指认
/// （不按砌体计）；已确认指认为非墙或轴线/标注层 = 已排除。
fn wall_bucket_basis(
    c: &GeoCandidate,
    assignments: &[LayerAssignment],
) -> (u8, &'static str, String) {
    let thick = (c.width_m * 1000.0).round() as i64;
    if let Some(a) = assignments
        .iter()
        .find(|a| !a.is_block && a.confirmed && a.name == c.layer)
    {
        return match a.kind {
            AssignKind::Wall => (
                0,
                "砌体",
                format!("图层[{}]已确认指认为墙体·厚{thick}mm", c.layer),
            ),
            AssignKind::ConcreteWall => (
                1,
                "混凝土剪力",
                format!("图层[{}]已确认指认为混凝土墙·厚{thick}mm", c.layer),
            ),
            _ => (
                3,
                "已排除",
                format!(
                    "图层[{}]已确认指认为{}·厚{thick}mm，不按墙算量",
                    c.layer,
                    a.kind.label()
                ),
            ),
        };
    }
    // beta.5 后端判定优先：排除原因/材质类/依据由 cad 识别给出
    if let Some(reason) = &c.exclusion_reason {
        return (3, "已排除", reason.clone());
    }
    if !c.material_basis.is_empty() {
        return match c.material_class {
            WallMaterialClass::Masonry => (0, "砌体", c.material_basis.clone()),
            WallMaterialClass::ShearWall | WallMaterialClass::ConcreteWall => {
                (1, "混凝土剪力", c.material_basis.clone())
            }
            WallMaterialClass::Unassigned => (2, "待指认", c.material_basis.clone()),
        };
    }
    if is_structural_reference_layer(&c.layer) {
        return (
            2,
            "待指认",
            format!(
                "图层[{}]为S-结构参照层·厚{thick}mm，未指认前不按砌体计",
                c.layer
            ),
        );
    }
    if is_suspicious_wall_layer(&c.layer) {
        return (
            2,
            "待指认",
            format!("图层[{}]为可疑图层·厚{thick}mm，待指认确认", c.layer),
        );
    }
    let cat = classify_layer_category(&c.layer);
    if matches!(cat, ComponentCategory::Axis | ComponentCategory::Annotation) {
        return (
            3,
            "已排除",
            format!(
                "图层[{}]为{}类图层·厚{thick}mm，不按墙算量",
                c.layer,
                cat.label()
            ),
        );
    }
    if !cat.is_wall() {
        return (
            2,
            "待指认",
            format!(
                "图层[{}]为{}类图层（非墙体层）·厚{thick}mm，待指认确认",
                c.layer,
                cat.label()
            ),
        );
    }
    if c.is_concrete_wall || cat == ComponentCategory::ConcreteWall {
        (
            1,
            "混凝土剪力",
            format!(
                "图层[{}]为混凝土墙类图层·厚{thick}mm{}",
                c.layer,
                if c.is_concrete_wall {
                    "（候选混凝土标记）"
                } else {
                    ""
                }
            ),
        )
    } else {
        (
            0,
            "砌体",
            format!("图层[{}]为墙体层·厚{thick}mm，无混凝土墙标记", c.layer),
        )
    }
}

/// 逐笔段卡材质判定依据（beta.6，Hardy 评审 4）：优先显示
/// 段记录生成时存的 material_label/material_basis（含混合段
/// 占比/核心筒缺证说明，审计口径与生成时一致）；仅旧数据
/// 无存依据时才由段图层 + 墙厚 + 已确认指认现生成兜底
/// （现生成看不到 S 重合/井道位置，结论可能与生成时不同，
/// 故不得覆盖已存依据）。
fn seg_material_basis(seg: &WallSegmentRecord, assignments: &[LayerAssignment]) -> String {
    if !seg.material_basis.trim().is_empty() {
        let label = if seg.material_label.trim().is_empty() {
            "材质待核对"
        } else {
            seg.material_label.trim()
        };
        let exclusion = if seg.exclusion_reason.trim().is_empty() {
            String::new()
        } else {
            format!(
                "；排除原因：{}（已按待核对计）",
                seg.exclusion_reason.trim()
            )
        };
        return format!(
            "材质判定：{label}（依据：{}）{exclusion}",
            seg.material_basis.trim()
        );
    }
    let probe = GeoCandidate {
        kind: GeoKind::Wall,
        layer: seg.layer.clone(),
        width_m: seg.thickness_m,
        ..Default::default()
    };
    let (_, bucket, basis) = wall_bucket_basis(&probe, assignments);
    format!("材质判定：{bucket}（依据：{basis}；旧数据无存依据，现生成兜底）")
}

/// 一幅（或整图）自动算量的结果：批量逐幅生成时汇总用，
/// 单幅入口直接把 status 显示到状态栏。
/// v1.3.0-beta.1 从逐笔行来源标签解析段 ID（core 逐笔行
/// source_label=`墙段{id}` 或 `墙段{id}，端点 …`）；生成后 app
/// 据此把段几何记录回填到行（见 generate_auto_rows_for_scope）。
fn seg_id_from_row(row: &CalcRow) -> Option<String> {
    let label = row.source_label.as_deref()?;
    let rest = label.strip_prefix("墙段")?;
    let id: String = rest
        .chars()
        .take_while(|c| !matches!(c, '，' | ',' | ' ' | '；' | ';'))
        .collect();
    let id = id.trim().to_string();
    if id.is_empty() { None } else { Some(id) }
}

/// 段记录一行摘要（fx 详情/右栏段卡/状态栏共用）：
/// L 净长 / H 计算高度 / T 墙厚 / 标记 / 确认 / 人工扣减。

/// 本地时间戳字符串（UTC+8，简单 civil 日期换算，不引重依赖）
fn local_now_string() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
        + 8 * 3600;
    let (days, tod) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

fn seg_summary_text(seg: &WallSegmentRecord) -> String {
    let h_txt = match seg.height_m {
        Some(h) => format!("H逐段高{h:.2}m"),
        None => "H组净高(层高-梁高)".to_string(),
    };
    let flags_txt = if seg.flags.is_empty() {
        "无标记".to_string()
    } else {
        format!("标记[{}]", seg.flags.join("/"))
    };
    let manual_txt = if seg.manual_deduction_m3 > 1e-9 {
        format!(
            "人工扣减{:.4}m³{}",
            seg.manual_deduction_m3,
            if seg.manual_deduction_note.trim().is_empty() {
                "（无说明待补）".to_string()
            } else {
                format!("（{}）", seg.manual_deduction_note.trim())
            }
        )
    } else {
        "无人工扣减".to_string()
    };
    format!(
        "墙段{} L净长{:.2}m {h_txt} T墙厚{}mm{} {flags_txt} {} {manual_txt}{}",
        seg.id,
        seg.length_m,
        (seg.effective_thickness_m() * 1000.0).round() as i64,
        if seg.manual_thickness_m.is_some() {
            format!(
                "（人工改厚，图示{}mm）",
                (seg.thickness_m * 1000.0).round() as i64
            )
        } else {
            String::new()
        },
        if seg.confirmed {
            "✓已确认"
        } else {
            "待核对(未确认)"
        },
        if seg.has_geometry() {
            ""
        } else {
            "（未关联段几何）"
        }
    )
}

/// 画布段中点标签（ASCII 小字库）：`W001 L8.94m T200`。
fn seg_canvas_label(seg: &WallSegmentRecord) -> String {
    format!(
        "{} L{:.2}m T{}",
        seg.id,
        seg.length_m,
        (seg.effective_thickness_m() * 1000.0).round() as i64
    )
}
fn seg_canvas_label_qty(seg: &WallSegmentRecord, qty: Option<f64>) -> String {
    match qty {
        Some(q) => format!("{} {:.3}M3", seg.id, q),
        None => seg_canvas_label(seg),
    }
}

/// 段编辑备注片段（可替换标记）：人工扣减/逐段高度变更时整段
/// 替换旧片段，备注不越改越长；两者皆无时返回空串（清除片段）。
fn seg_edit_note_chunk(seg: &WallSegmentRecord) -> String {
    let mut parts: Vec<String> = Vec::new();
    if seg.manual_deduction_m3 > 1e-9 {
        parts.push(format!(
            "人工扣减{:.4}m³{}（与自动扣减分开记账、公式明示[人工扣减]，重新生成按段ID回填，不与洞口/柱重叠双扣）",
            seg.manual_deduction_m3,
            if seg.manual_deduction_note.trim().is_empty() {
                "无说明待补".to_string()
            } else {
                format!("说明：{}", seg.manual_deduction_note.trim())
            }
        ));
    }
    if let Some(h) = seg.height_m {
        parts.push(format!(
            "逐段高度{h:.2}m（公式[逐段墙高]，不再扣梁高；重新生成按段ID回填）"
        ));
    }
    if let Some(t) = seg.manual_thickness_m {
        parts.push(format!(
            "人工改墙厚{}mm（图示{}mm，洞口扣减已按新旧厚比例换算；重新生成按段ID回填）",
            (t * 1000.0).round() as i64,
            (seg.thickness_m * 1000.0).round() as i64
        ));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("；[段编辑]{}", parts.join("；"))
    }
}

/// 把段编辑片段写入行备注（先截掉旧 `[段编辑]` 片段再追加）。
fn apply_seg_edit_note(row: &mut CalcRow) {
    if let Some(pos) = row.note.find("；[段编辑]") {
        row.note.truncate(pos);
    }
    if let Some(seg) = &row.seg {
        let chunk = seg_edit_note_chunk(seg);
        row.note.push_str(&chunk);
    }
}

struct AutoGenOutcome {
    generated: bool,
    item_count: usize,
    wall_volume_m3: f64,
    status: String,
}

impl AutoGenOutcome {
    fn blocked(status: String) -> Self {
        Self {
            generated: false,
            item_count: 0,
            wall_volume_m3: 0.0,
            status,
        }
    }
}

/// 从一段文字里提取楼层提及：「六至十一层」「6-11F」「地下一层」
/// 「6F」「六层」。只认明示楼层（层/F 锚点），裸数字不猜；
/// 单层解析复用 core `parse_floor_label`。
fn floor_mention_in_text(text: &str) -> Option<ScopeFloor> {
    let t: String = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| match c {
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap(),
            '～' | '〜' | '—' | '–' | '－' => '~',
            c => c,
        })
        .collect();
    let chars: Vec<char> = t.chars().collect();
    // 「B1」地下层（楼层框占位即此式）：B 前非字母数字、B 后数字
    for (i, &c) in chars.iter().enumerate() {
        if !matches!(c, 'B' | 'b')
            || (i > 0 && chars[i - 1].is_ascii_alphanumeric())
            || !chars.get(i + 1).is_some_and(|n| n.is_ascii_digit())
        {
            continue;
        }
        let mut j = i + 1;
        while j < chars.len() && chars[j].is_ascii_digit() {
            j += 1;
        }
        if chars.get(j).is_some_and(|n| n.is_ascii_alphanumeric()) {
            continue;
        }
        let num: String = chars[i + 1..j].iter().collect();
        if let Ok(n) = num.parse::<i32>() {
            if n > 0 && n <= 20 {
                return Some(ScopeFloor::Single(-n));
            }
        }
    }
    // 「X层」锚点：取以「层」结尾的后缀（长优先，容「地下一层」
    // 不被「一层」抢先），区间「A至B层/A~B层」先于单层判定
    for (i, &c) in chars.iter().enumerate() {
        if c != '层' {
            continue;
        }
        let start_min = i.saturating_sub(10);
        for start in start_min..=i {
            let seg: String = chars[start..=i].iter().collect();
            for sep in ["至", "到", "~", "-"] {
                if let Some(pos) = seg.find(sep) {
                    let (a_txt, b_txt) = (&seg[..pos], &seg[pos + sep.len()..]);
                    if let (Some(a), Some(b)) = (parse_floor_label(a_txt), parse_floor_label(b_txt))
                    {
                        if a != b && (a - b).abs() <= 80 {
                            return Some(ScopeFloor::Range(a.min(b), a.max(b)));
                        }
                    }
                }
            }
        }
        for start in start_min..i {
            let seg: String = chars[start..=i].iter().collect();
            if let Some(f) = parse_floor_label(&seg) {
                return Some(ScopeFloor::Single(f));
            }
        }
    }
    // 「XF」锚点：6F / 6-11F / B1（地下）/ -1F
    for (i, &c) in chars.iter().enumerate() {
        if c != 'F' && c != 'f' {
            continue;
        }
        if chars.get(i + 1).is_some_and(|n| n.is_ascii_alphanumeric()) {
            continue;
        }
        let mut j = i;
        while j > 0 && chars[j - 1].is_ascii_digit() {
            j -= 1;
        }
        if j == i {
            continue;
        }
        let num: String = chars[j..i].iter().collect();
        let Ok(b) = num.parse::<i32>() else { continue };
        if b == 0 || b.abs() > 200 {
            continue;
        }
        // 区间 6-11F / 6~11F
        if j >= 2 && matches!(chars[j - 1], '-' | '~') {
            let mut k = j - 1;
            while k > 0 && chars[k - 1].is_ascii_digit() {
                k -= 1;
            }
            if k < j - 1 {
                let a_txt: String = chars[k..j - 1].iter().collect();
                if let Ok(a) = a_txt.parse::<i32>() {
                    if a != b && a > 0 && (a - b).abs() <= 80 {
                        return Some(ScopeFloor::Range(a.min(b), a.max(b)));
                    }
                }
            }
            // -1F 地下
            if chars[j - 1] == '-' && (j < 2 || !chars[j - 2].is_ascii_alphanumeric()) {
                return Some(ScopeFloor::Single(-b));
            }
        }
        // B1F 地下
        if j >= 1 && matches!(chars[j - 1], 'B' | 'b') {
            return Some(ScopeFloor::Single(-b));
        }
        return Some(ScopeFloor::Single(b));
    }
    None
}

/// 分幅楼层推断：优先用户填的分幅楼层；为空时看幅内图名文字
/// （「六层平面图」式标题，注释/引用式提及不算图名）。图名给出
/// 多个不同楼层时不猜，返回 None。
fn infer_scope_floor(cad: &CadDocument, scope: &SheetScope) -> Option<(ScopeFloor, bool)> {
    let floor_txt = scope.floor.trim();
    if !floor_txt.is_empty() {
        return floor_mention_in_text(floor_txt)
            .or_else(|| parse_floor_label(floor_txt).map(ScopeFloor::Single))
            .map(|f| (f, false));
    }
    let mut found: Vec<ScopeFloor> = Vec::new();
    for item in cad.text_items.iter().filter(|t| scope.contains(t.x, t.y)) {
        let text: String = item.text.chars().filter(|c| !c.is_whitespace()).collect();
        let Some(plan_pos) = text.find("平面图").or_else(|| text.find("楼层平面")) else {
            continue;
        };
        // 图名须靠前且非注释/引用句（同 sheet_scope 分类口径）
        if text[..plan_pos].chars().count() > 12
            || text.contains('见')
            || text.contains('。')
            || text.contains('；')
            || text.contains(';')
        {
            continue;
        }
        if let Some(f) = floor_mention_in_text(&text[..plan_pos]) {
            if !found.contains(&f) {
                found.push(f);
            }
        }
    }
    match found.as_slice() {
        [f] => Some((*f, true)),
        _ => None,
    }
}

/// 某分幅楼层的层高候选（去重）：区间取各层候选交集（整段同高
/// 才预填）；楼层未知时只用通用/标准层条目。多个候选 = 多栋/
/// 多表冲突，调用方提示用户按本栋选，不擅自取首个。
fn storey_candidates(entries: &[StoreyHeightEntry], floor: Option<ScopeFloor>) -> Vec<f64> {
    match floor {
        Some(ScopeFloor::Single(f)) => storey_height_candidates_for_floor(entries, f),
        Some(ScopeFloor::Range(a, b)) => {
            let mut common = storey_height_candidates_for_floor(entries, a);
            for f in (a + 1)..=b {
                let cands = storey_height_candidates_for_floor(entries, f);
                common.retain(|h| cands.iter().any(|c| (c - h).abs() < 0.001));
                if common.is_empty() {
                    break;
                }
            }
            common
        }
        None => {
            let mut out: Vec<f64> = Vec::new();
            for e in entries
                .iter()
                .filter(|e| e.floor_from.is_none() && e.floor_to.is_none())
            {
                if let Some(h) = e.height_m {
                    if !out.iter().any(|v| (v - h).abs() < 0.001) {
                        out.push(h);
                    }
                }
            }
            out
        }
    }
}

/// 候选层高是否由标高差推导（非图纸明示，预填提示须明示）。
fn storey_height_is_derived(
    entries: &[StoreyHeightEntry],
    floor: Option<ScopeFloor>,
    height_m: f64,
) -> bool {
    entries.iter().any(|e| {
        e.height_derived_from_elevation
            && e.height_m.is_some_and(|h| (h - height_m).abs() < 0.001)
            && match floor {
                Some(ScopeFloor::Single(f)) => e.covers_floor(f),
                Some(ScopeFloor::Range(a, b)) => e.covers_floor(a) && e.covers_floor(b),
                None => e.floor_from.is_none(),
            }
    })
}

/// v1.2.0 短图层名：$0$/$ 末段（完整名只进悬停/选中详情）
fn short_layer_name(name: &str) -> &str {
    let seg = name.rsplit("$0$").next().unwrap_or(name);
    seg.rsplit('$').next().unwrap_or(seg)
}
/// v1.2.0 fx 顶层 +/- 拆解（括号内不拆），逐项核对用
fn split_formula_top_level(f: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in f.chars() {
        match ch {
            '(' | '（' => depth += 1,
            ')' | '）' => depth -= 1,
            _ => {}
        }
        if depth == 0 && (ch == '+' || ch == '-') && !cur.trim().is_empty() {
            out.push(cur.trim().to_string());
            cur = String::new();
            cur.push(ch);
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}
/// 未映射杂块名判定（无类别关键词的随机块名）
fn is_unmapped_block_name(name: &str) -> bool {
    let n = name.trim();
    if n.is_empty() {
        return true;
    }
    let known = [
        "门", "窗", "柱", "墙", "梁", "GZ", "KZ", "M0", "C1", "FM", "MC", "楼梯", "电梯", "家具",
        "洁具", "空调",
    ];
    if known.iter().any(|k| n.contains(k)) {
        return false;
    }
    // 纯字母空格串或长数字串视为杂块
    (n.chars().all(|c| c.is_ascii_alphabetic() || c == ' ') && n.len() >= 3)
        || (n.chars().filter(|c| c.is_ascii_digit()).count() >= 8)
}
/// 导入诊断警告：天正/代理等不支持实体、或无几何时给出醒目提示与处理办法。
/// 数据来自 gcsp-cad 的 ImportDiagnostics/uncertain_items，app 只负责展示。
fn cad_import_warning(cad: &CadDocument) -> Option<String> {
    let scale_warns = scale_sanity_warnings(cad);
    let base = cad_import_warning_inner(cad);
    match (base, scale_warns.is_empty()) {
        (Some(b), false) => Some(format!("{b} ⚠ 尺度合理性：{}", scale_warns.join("；"))),
        (Some(b), true) => Some(b),
        (None, false) => Some(format!("⚠ 尺度合理性警告：{}", scale_warns.join("；"))),
        (None, true) => None,
    }
}

fn cad_import_warning_inner(cad: &CadDocument) -> Option<String> {
    let dg = &cad.diagnostics;
    let unsupported = dg.unsupported_count;
    let proxy_total = dg.proxy_entity_count + dg.proxy_object_count;
    let no_geometry = cad.primitives.is_empty();
    // cad 层已生成代理/天正警告文案（含 LCZH 指引）时优先展示
    if let Some(w) = dg.proxy_warning.as_ref().filter(|w| !w.trim().is_empty()) {
        let mut msg = format!("⚠ 导入诊断（天正/代理对象）：{w}");
        if unsupported > proxy_total {
            msg.push_str(&format!(
                " 另有 {} 个其他不支持实体。",
                unsupported - proxy_total
            ));
        }
        return Some(msg);
    }
    if unsupported == 0 && proxy_total == 0 && dg.custom_classes.is_empty() && !no_geometry {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    if proxy_total > 0 {
        parts.push(format!(
            "代理实体 {} 个、代理对象 {} 个（天正等自定义对象）",
            dg.proxy_entity_count, dg.proxy_object_count
        ));
    }
    let tangent_classes: Vec<&str> = dg
        .custom_classes
        .iter()
        .filter(|c| c.is_tangent_like)
        .map(|c| c.record_name.as_str())
        .collect();
    if !tangent_classes.is_empty() {
        parts.push(format!(
            "疑似天正自定义类 {} 类（{}）",
            tangent_classes.len(),
            tangent_classes
                .iter()
                .take(5)
                .copied()
                .collect::<Vec<_>>()
                .join("、")
        ));
    } else if !dg.custom_classes.is_empty() {
        parts.push(format!("自定义类 {} 类", dg.custom_classes.len()));
    }
    if unsupported > proxy_total {
        parts.push(format!(
            "{} 个其他实体不支持解析（曲面等）",
            unsupported - proxy_total
        ));
    }
    if no_geometry {
        parts.push("未识别出标准几何线".into());
    }
    if parts.is_empty() {
        return None;
    }
    let mut msg = format!(
        "⚠ 导入诊断：{}，可能漏量。处理办法：在天正/AutoCAD 中打开该图纸，执行 LCZH 导出 T3/DXF 后重新导入，再核对工程量。",
        parts.join("；")
    );
    let note = cad.note.trim();
    if !note.is_empty() {
        msg.push_str(&format!("（导入备注：{note}）"));
    }
    Some(msg)
}

/// 导入诊断项数（横幅默认收起为「⚠ N项」用，与 cad_import_warning 同口径）
fn cad_import_warning_count(cad: &CadDocument) -> usize {
    let dg = &cad.diagnostics;
    let proxy_total = dg.proxy_entity_count + dg.proxy_object_count;
    let mut n = scale_sanity_warnings(cad).len();
    if dg
        .proxy_warning
        .as_ref()
        .is_some_and(|w| !w.trim().is_empty())
    {
        n += 1;
        if dg.unsupported_count > proxy_total {
            n += 1;
        }
        return n;
    }
    if proxy_total > 0 {
        n += 1;
    }
    if !dg.custom_classes.is_empty() {
        n += 1;
    }
    if dg.unsupported_count > proxy_total {
        n += 1;
    }
    if cad.primitives.is_empty() {
        n += 1;
    }
    n
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceTab {
    Cad,
    TreeTable,
    Summary,
}

/// 图纸页右栏页签（评审顺序4）：切换只显示对应区块，画布空间让给图纸
#[derive(Clone, Copy, PartialEq, Eq)]
enum CadSideTab {
    /// 图层指认 + 图纸集 + 映射模板 + 图层列表
    Layers,
    /// 选中对象 + 确认入表
    Selected,
    /// 几何识别 + 平法钢筋识别结果
    Results,
    /// 待确认队列 + 重导差异报告
    Pending,
}

impl CadSideTab {
    fn label(&self) -> &'static str {
        match self {
            CadSideTab::Layers => "图层",
            CadSideTab::Selected => "选中",
            CadSideTab::Results => "识别结果",
            CadSideTab::Pending => "待处理",
        }
    }
}

/// 计算书状态筛选（全部/待核对/手动覆盖/错误）
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStatusFilter {
    All,
    Pending,
    ManualOverride,
    Error,
}

impl RowStatusFilter {
    fn label(&self) -> &'static str {
        match self {
            RowStatusFilter::All => "全部",
            RowStatusFilter::Pending => "待核对",
            RowStatusFilter::ManualOverride => "手动覆盖",
            RowStatusFilter::Error => "错误",
        }
    }
    fn matches(&self, st: ReviewStatus) -> bool {
        match self {
            RowStatusFilter::All => true,
            RowStatusFilter::Pending => st == ReviewStatus::Pending,
            RowStatusFilter::ManualOverride => st == ReviewStatus::ManualOverride,
            RowStatusFilter::Error => st == ReviewStatus::Error,
        }
    }
}

/// 图纸测量工具：拾取 / 两点测长 / 点选面积 / 图块点选排除
#[derive(Clone, Copy, PartialEq, Eq)]
enum CadTool {
    Pick,
    MeasureLength,
    MeasureArea,
    /// 手动描面积：依次点多边形顶点，点「完成描面积」按鞋带公式算面积
    /// （扫描 PDF 手动量测/无闭合环时用，不依赖识别结果）
    MeasurePolygon,
    BlockExclude,
    /// beta.17 分幅框选：在画布拖拽框出算量范围（评审步骤7）
    ScopeSelect,
    /// beta.35 框选忽略：图框内索引图/表格区拖拽框选，区内不识别
    IgnoreZone,
}

impl CadTool {
    fn label(&self) -> &'static str {
        match self {
            CadTool::Pick => "拾取",
            CadTool::MeasureLength => "测长(两点)",
            CadTool::MeasureArea => "点选面积",
            CadTool::MeasurePolygon => "描面积",
            CadTool::BlockExclude => "图块排除",
            CadTool::ScopeSelect => "分幅框选",
            CadTool::IgnoreZone => "框选忽略",
        }
    }
}

/// 待确认入表的量测（测量工具/选中对象产生，点「确认入表」才写计算书）
#[derive(Clone)]
struct PendingMeasure {
    layer: String,
    block_name: Option<String>,
    kind: MeasureKind,
    value: f64,
    unit: String,
    label: String,
    name: String,
}

/// 拾取墙段（1.3.0 第3批点一笔墙）：首次点击自动算当前图幅
/// 逐段墙网并缓存（与自动算量同一 detect/build_wall_network
/// 入口、同一勾选口径，段号一致），点到中心线距离 ≤ 半墙厚
/// +8px 命中只高亮一段。record 为段记录快照（长度自动带出，
/// 墙高/墙厚在右栏墙段卡人工填），openings 为本段挂载洞口
/// （确认行长×高×厚不扣洞口时明示待人工扣减）。
#[derive(Clone)]
struct PickedWallSeg {
    record: WallSegmentRecord,
    opening_count: usize,
    opening_area_m2: f64,
}

/// 拾取墙网缓存：key 含图纸/图幅/勾选/指认/忽略区签名，
/// 任一变化即重算，避免拿旧分段拾取（段号与自动算量一致）。
#[derive(Clone)]
struct PickWallCache {
    key: String,
    segs: Vec<PickedWallSeg>,
}

/// 点到线段距离（图纸原始坐标）。
fn point_segment_dist_raw(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (qx, qy) = (a.0 + dx * t, a.1 + dy * t);
    ((p.0 - qx).powi(2) + (p.1 - qy).powi(2)).sqrt()
}

/// 两段记录是否同一段（防重复计量）：同图纸同图幅同段 ID，
/// 或几何快照一致（端点互换容差内、段长接近）——段号因
/// 重新识别微调时仍认同一段。容差按图纸原始坐标：端点
/// 1.0 单位（mm 图纸即 1mm）/段长 1cm。
fn same_wall_segment(a: &WallSegmentRecord, b: &WallSegmentRecord) -> bool {
    if a.drawing_id != b.drawing_id || a.scope_tag != b.scope_tag {
        return false;
    }
    if !a.id.is_empty() && a.id == b.id {
        return true;
    }
    match (a.a, a.b, b.a, b.b) {
        (Some(aa), Some(ab), Some(ba), Some(bb)) => {
            let d =
                |p: (f64, f64), q: (f64, f64)| ((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt();
            let direct = d(aa, ba).max(d(ab, bb));
            let swapped = d(aa, bb).max(d(ab, ba));
            direct.min(swapped) <= 1.0 && (a.length_m - b.length_m).abs() <= 0.01
        }
        _ => false,
    }
}

/// v1.2.0: 未保存拦截——新建/打开前若 is_dirty，先挂起动作等用户二次确认
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingUnsavedAction {
    CreateProject,
    OpenProject,
    /// beta.31 C4 新建空白 / 打开示例（同走未保存拦截）
    BlankProject,
    SampleProject,
}

/// 图纸画布快捷键动作（画布获得焦点后：+/- 缩放、0 复位、F 主体、方向键平移）
#[derive(Clone, Copy, PartialEq, Eq)]
enum CadKeyAction {
    ZoomIn,
    ZoomOut,
    Reset,
    FitBody,
    PanLeft,
    PanRight,
    PanUp,
    PanDown,
    /// Esc：取消当前工具/清除选中（评审 beta.17）
    Cancel,
}

#[derive(Clone)]
enum AppMsg {
    InitTray,
    DragPollTick(DragTickResult),
    ToggleSettingsPanel,
    /// 1.3.0第2批 行详情右栏展开/收起、左树⋯菜单、外观分段设置
    ToggleDetailRail,
    ToggleTreeMenu,
    SetDarkTheme(bool),
    ToggleMinimizeToTray,
    ToggleDarkTheme,
    ToggleWizardPanel,
    ToggleConstants,
    /// beta.9 拖拽预览线开关（设置面板）
    ToggleDragPreviewLine,
    ConfirmDiscardPending,
    CancelDiscardPending,
    SwitchTab(WorkspaceTab),
    SetDecimals(u8, u8),
    ResetPanelSizes,
    SetRowHeight(f64),

    Undo,
    Redo,

    ToggleNewProjBar,
    EditNewProjName(String),
    ToggleNewDiv(usize),
    ApplyNewPreset([bool; 9]),
    ConfirmCreateProject,
    /// beta.31 C4 直接新建空白工程（无示例行，保留默认参数/映射）
    NewBlankProject,
    /// beta.31 C4 打开内置示例工程（core ProjectDoc::default 示例行）
    OpenSampleProject,

    EditProjectName(String),
    PickOpenProject,
    ProjectOpened(Result<(PathBuf, ProjectDoc), String>),
    SaveProject,
    PickSaveProject,
    ProjectSaved(Result<PathBuf, String>),
    /// beta.8 导出 Excel：true=当前计算表，false=全部工程总表
    PickExportXlsx(bool),
    /// beta.12 导出 PDF 计算书（清单+公式+来源）；beta.8 同上范围
    PickExportPdf(bool),
    XlsxExported(Result<PathBuf, String>),

    SelectRow(usize),
    ToggleGroupCollapse(usize),
    ExpandAllGroups(bool),
    FocusTreeBranch(Option<usize>),
    /// beta.8 多计算表：None=全部工程总表，Some(id)=切换当前表
    SelectCalcSheet(Option<String>),
    /// beta.9 左树选中文件夹（双击原地改名）
    SelectCalcFolder(String),
    /// beta.9 左树展开/折叠（key: root / folder:id / sheet:id）
    ToggleTreeNode(String),
    /// beta.9 同级上移(-1)/下移(+1)选中文件夹或当前表
    TreeMoveSibling(i32),
    AddCalcSheet,
    AddCalcFolder,
    DuplicateCalcSheet,
    DeleteCalcSheet,
    /// beta.9 原地重命名：开始/草稿/确认(Enter)/取消(Esc)
    BeginTreeRename,
    EditTreeRenameDraft(String),
    CommitTreeRename,
    CancelTreeRename,
    /// beta.9 选中节点移入下一位置（循环含顶层，防环）
    MoveTreeNodeInto,
    DeleteCalcFolder,
    /// beta.9 关闭公式检查结果面板（按钮结果色保留）
    DismissCheckPanel,
    /// beta.9 常量区：选中用户常量(参数下标)/新建/删除/导出CSV
    SelectConst(Option<usize>),
    NewConst,
    DeleteConst,
    ExportConsts,
    ToggleFocusOnly,
    LocateSelectedSource,

    EditName(String),
    /// beta.7 部位列编辑（CalcRow.location，与名称编辑同机制）
    EditLocation(String),
    /// beta.7 不计标志切换（行下标）：不计入合计/汇总，撤销一步
    ToggleRowExclude(usize),
    /// beta.7 单元格选中（行下标, 列 pos, Shift=设第二种子行）
    SelectCell(usize, u8, bool),
    /// beta.7 填充柄拖拽：按下/移动/松手（窗口客户区 y DIP）、取消
    FillDragStart(f64),
    FillDragMoved(f64),
    FillDragReleased(f64),
    FillDragCancel,
    /// beta.7 填充柄指针捕获丢失/取消：只取消拖拽预览，
    /// 不清单元格选中（正常松手后也会触发捕获丢失）
    FillDragAbort,
    /// beta.7 填充拖拽移动事件合并丢弃（16ms 节流）
    FillDragCoalesced,
    EditVarName(String),
    EditFormula(String),
    /// beta.22 件数（count_expr）/项目编码/项目特征界面可填
    EditCount(String),
    EditItemCode(String),
    EditItemFeature(String),
    /// beta.32 编号可编辑（custom_code，空=自动编号）
    EditCustomCode(String),
    /// beta.22 按钮收纳「更多」展开/收起
    ToggleMoreButtons,
    /// beta.22 键盘录入：true=回车下一行（末行加行），false=Tab下一格
    TableKeyNav(bool),
    SelectUnitDropdown(Option<usize>),
    EditNote(String),
    AppendFormulaToken(&'static str),
    /// beta.9 公式补全：点击候选插入（文本末尾近似光标）
    ApplyFormulaCompletion(String),

    AddItemRow,
    AddGroupRow,
    PromoteLevel,
    DemoteLevel,
    DuplicateSelectedRow,
    MoveRowUp,
    MoveRowDown,
    DeleteSelectedRow,

    SelectWizardSpec(Specialty),
    SelectWizard(WizardKind),
    EditWizardField(usize, String),
    ApplyWizardToTree,

    PickImportCad,
    /// beta.10 多图纸批量导入（文件对话框多选）
    PickImportCadBatch,
    /// 批量导入结果 (文件名, 结果)，文件名供扫描 PDF 手动入口标注来源
    CadBatchLoaded(Vec<(String, Result<CadDocument, String>)>),
    LoadDemoCad,
    CadLoaded(Result<CadDocument, String>),
    /// 扫描 PDF 手动量测入口 (文件名, cad 层错误文案)：不只报错，
    /// 引导两点校准 + 手动描量测（见 scan_pdf_notice 横幅）
    CadScanPdfDetected(String, String),
    DismissScanPdfNotice,
    /// 创建空白手动量测图纸（无图片底图，网格参考 + 校准后描量测）
    CreateManualSheet,
    /// 两点校准开关：开启后画布依次点两点，再填实际距离应用
    ToggleCalib,
    EditCalibMeters(String),
    ApplyCalib,
    /// 手动输入比例 scale（米/图纸单位，如 0.001）并应用到当前图纸
    EditManualScale(String),
    ApplyManualScale,
    FinishPolygonMeasure,
    UndoPolygonPoint,
    ClearPolygonPoints,
    SelectSavedDrawing(usize),
    ToggleCadLayerVisible(String),
    ToggleCadLayerSemantic(String),
    ClearCadHighlight,
    FocusCadLayer(String),
    FocusCadRegion(String, usize),
    CadCanvasClicked(f64, f64),
    /// (x, y, 中键按下, 画布左上角客户区DIP x, y)
    CadPointerPressed(f64, f64, bool, f64, f64),
    /// (x, y, 左键按下, 中键按下, 画布左上角 x, y)
    CadPointerMoved(f64, f64, bool, bool, f64, f64),
    CadPointerReleased(f64, f64),
    /// beta.23 指针移动事件合并：16ms 内重复移动丢弃（每帧最多一次）
    CadPointerCoalesced,
    /// 双缓冲后帧解码完成（seq）：翻到前台显示，旧帧留作后缓冲
    CadFrameOpened(u64),
    /// 双缓冲后帧解码失败（seq）：丢弃后帧，继续显示旧帧
    CadFrameFailed(u64),
    CadKey(CadKeyAction),
    SetCadCategoryFilter(Option<ComponentCategory>),
    CadShowFullBounds,
    CadCycleCanvasSize,
    ImportCadLayerLength(String),
    ImportCadClosedRegion(String, usize, bool),
    ImportCadBlockCount(String, String),
    GenerateComponentRows,
    // 平法钢筋识别：扫描当前图纸文字标注 / 勾选 / 确认生成钢筋行
    ScanRebarAnnotations,
    /// beta.13 Windows 系统 OCR 识别底图文字 → text_items → 平法解析
    RunOcr,
    OcrDone(Result<Vec<ocr::OcrLine>, String>),
    /// beta.13 一键导出诊断包（版本/日志/导入诊断文本）
    ExportDiagnostics,
    ToggleRebarChecked(usize),
    SetAllRebarChecked(bool),
    ConfirmGenerateRebarRows,
    CloseRebarPanel,
    /// 平法列表点「定位」：画布缩放至标注位置并红色高亮
    LocateRebarAnnotation(usize),
    // beta.9 几何识别：扫描墙/柱/门/窗候选 / 勾选 / 确认按类型生成计算行
    ScanGeometry,
    ToggleGeoChecked(usize),
    SetAllGeoChecked(bool),
    ConfirmGenerateGeoRows,
    CloseGeoPanel,
    /// beta.16 图层指认：打开预选清单 / 点类别按钮循环切换 / 一次确认存映射
    OpenLayerAssign,
    CycleAssignKind(usize),
    ConfirmLayerAssign,
    CloseLayerAssign,
    /// 几何列表点「定位」：画布缩放至候选 bounds 并红色高亮
    LocateGeoCandidate(usize),
    /// 计算书表格分页（窗口化构建）
    TablePageDelta(i32),

    // beta.3 计算书：搜索/状态筛选/行状态/公式检查/自定义模板
    EditRowSearch(String),
    SetRowStatusFilter(RowStatusFilter),
    SetRowReviewStatus(usize, ReviewStatus),
    ToggleRowLocked(usize),
    RunFormulaCheck,
    LocateIssue(usize),
    SaveCurrentFormulaAsTemplate,
    ApplyCustomTemplate(usize),

    // beta.3 图纸：测量工具/确认入表/待确认队列/单位/图纸集/映射/重导差异
    SetCadTool(CadTool),
    ConfirmPendingToTable,
    ClearPendingMeasure,
    FocusUncertain(usize),
    SetCadUnit(DrawingUnit),
    EditDrawingMeta(u8, String),
    SaveLayerAsMapping(String),
    ApplyMappings,
    DeleteMapping(usize),
    PickReimportCad,
    CadReimportLoaded(Result<CadDocument, String>),
    ApplyHeldDiff,
    DismissDiffReport,
    /// beta.10 导出图纸版本差异报告（Excel 概要+明细）
    ExportDiffReport,
    ClearBlockExclusions,
    // beta.4 映射/自定义模板字段编辑 + 表头拖宽
    EditMappingField(usize, u8, String),
    EditCustomTemplateField(usize, u8, String),
    EditCustomTemplateParam(usize, usize, u8, String),
    DeleteCustomTemplate(usize),
    ColDragPressed(f64),
    ColDragMoved(f64, bool),
    /// beta.31 松手坐标：补齐合并丢弃的末段位移后保存
    ColDragReleased(f64),
    /// beta.31 指针移出表头：清列界悬停高亮
    ColDragExited,
    /// beta.31 列宽拖拽/悬停移动事件合并丢弃（16/33ms 节流）
    ColDragCoalesced,
    ToggleSidebar,
    /// 1.3.1 点菜单外任意处：收起新建/打开/⋯更多/左树菜单
    CloseMenus,
    /// 1.3.1 Esc：先关菜单，再关设置、公式模板、结果浮窗
    EscapePressed,
    // 工程参数表（core ProjectDoc.parameters）
    ToggleParamsPanel,
    /// 新增参数：预设下标，usize::MAX = 自定义参数
    AddProjectParam(usize),
    /// 编辑参数行 (行下标, 字段 0=参数名 1=值 2=单位 3=说明, 文本)
    EditProjectParam(usize, u8, String),
    DeleteProjectParam(usize),
    // 汇总分组行定位：到计算书行 / 到图纸来源
    LocateSummaryRow(usize),
    LocateSummaryDrawing(usize),
    /// 汇总页分页：上一页(-1)/下一页(+1)，每页只构建 60 行 View
    SummaryPageDelta(i32),
    // beta.17 评审步骤7：分幅框选 + 复核着色
    /// 按图框自动分幅（无图框时空间聚类）
    DetectSheetScopes,
    /// 选定分幅下标（None=整图算量）
    SelectSheetScope(Option<usize>),
    /// 编辑当前分幅楼层/层高/层数 (字段 0=楼层 1=层高m 2=层数, 文本)
    EditScopeField(u8, String),
    /// beta.29 A2 计算全部平面图幅：逐幅扫描+生成（排除幅跳过，
    /// 层高缺失的幅跳过并汇总提示，不静默用默认层高）
    GenerateAllPlanScopes,
    /// beta.29 A1 确认整图层高：整图（不分幅）算量前用户确认
    /// 工程参数/默认层高，确认值记入状态，改值后须重新确认
    ConfirmWholeStoreyHeight,
    /// 复核着色开关（类别着色+未认领墙线标红 / 原始颜色）
    ToggleReviewColoring,
    /// 编号徽章开关（beta.28：开=全部编号徽章，关=只选中/悬停+
    /// 抽稀小点，闭合环徽章同步 Auto/SelectedAndHover）
    ToggleMarkerBadges,
    // 评审顺序4 界面：右栏页签 / 诊断横幅展开 / 操作说明展开
    SetCadSideTab(CadSideTab),
    /// beta.30 B1/B2 设置/映射覆盖弹窗开关（切页签自动关闭）
    ToggleMappingPanel,
    /// beta.30 B2 闭合环按图层折叠展开
    ToggleLayerRegions(String),
    /// beta.30 B7 点步骤 chip 选步（显示该步工具一行）
    SetCadStep(usize),
    /// beta.30 B4 指针移出画布清悬停
    CadPointerExited,
    /// beta.30 B8 识别结果分组展开/整组勾选/展开更多
    ToggleGeoGroup(String),
    SetGeoGroupChecked(String),
    MoreGeoGroup(String),
    ToggleRebarGroup(String),
    SetRebarGroupChecked(String),
    MoreRebarGroup(String),
    ToggleDiagBanner,
    ToggleCadHelp,
    /// beta.31 C5 关闭自动算量结果面板
    CloseAutoResult,
    /// beta.33 生成前预览确认（true=计算全部图幅，false=单幅自动算量）
    ConfirmAutoPreview(bool),
    CancelAutoPreview,
    /// beta.33 待处理整组忽略/恢复（按类型键）
    TogglePendingGroupIgnored(String),
    /// beta.33 计算书列显隐开关（0引用 1来源 2备注）
    ToggleTableColumn(u8),
    /// beta.33 A4 预览里填门窗分组高度（键, 文本）
    EditDwHeight(String, String),
    EditTieField(String, String),
    ClearIgnoreZones,
    /// beta.34 顶栏菜单：新建 ▾ / 打开 ▾ 展开行
    ToggleNewMenu,
    ToggleOpenMenu,
    /// beta.34 本分部全部标为已核对
    VerifyCurrentDivision,
    /// beta.34 点来源列跳图上对应墙段（行下标）
    LocateRowSource(usize),
    /// beta.34 适应（墙柱外包+5%边距）
    CadFitAdapt,
    /// v1.2.0 fx 超长公式悬浮展开/收起
    ToggleFxExpand,
    /// v1.2.0 抹灰含梁侧口径开关
    TogglePlasterBeamSide,
    /// v1.2.0 图纸页左栏筛选（与计算书搜索独立）
    EditCadSearch(String),
    ToggleUnmappedBlocks,
    ToggleDiagUnsupported,
    ToggleTemplateHelp,
    OpenDraftDir,
    // v1.3.0-beta.1 逐笔墙段编辑（右栏「选中」页段卡）
    EditSegManualW(String),
    EditSegManualH(String),
    EditSegManualM3(String),
    EditSegManualNote(String),
    /// 人工扣减类型选择（0构造柱/1门窗/2其他，见 SEG_MANUAL_TYPES）
    SetSegManualType(u8),
    EditSegManualSource(String),
    EditSegHeight(String),
    /// 按宽×高×墙厚应用人工扣减
    ApplySegManualArea,
    /// 按直接 m³ 应用人工扣减
    ApplySegManualM3,
    ClearSegManual,
    ApplySegHeight,
    ClearSegHeight,
    /// 确认/取消确认本段（红绿灯切换）
    ToggleSegConfirmed,
    /// 中点拆分本段为 a/b 两段
    SplitSegMidpoint,
    ToggleSegEditExpanded,
    ToggleSegCredExpanded,
    // 1.3.0第3批 点一笔墙/改墙厚/删框选图幅
    EditSegThickness(String),
    ApplySegThickness,
    ClearSegThickness,
    EditPickWallHeight(String),
    EditPickWallThickness(String),
    /// 拾取墙段卡「用层高」填墙高
    PickWallUseStoreyHeight,
    /// 拾取墙段卡「用图示厚」填墙厚
    PickWallUseDrawingThickness,
    /// 确认拾取墙段生成长×高×厚一行（已在表则定位那行）
    ConfirmPickedWall,
    ClearPickedWall,
    /// 删除当前框选图幅（仅 Manual 来源）
    DeleteActiveScope,
}

fn msg_project_name(s: Rc<str>) -> AppMsg {
    AppMsg::EditProjectName(s.to_string())
}
fn msg_new_proj_name(s: Rc<str>) -> AppMsg {
    AppMsg::EditNewProjName(s.to_string())
}
fn msg_edit_name(s: Rc<str>) -> AppMsg {
    AppMsg::EditName(s.to_string())
}
fn msg_edit_location(s: Rc<str>) -> AppMsg {
    AppMsg::EditLocation(s.to_string())
}
/// beta.7 填充柄拖拽移动合并（16ms，与表头列宽拖拽同口径）：
/// 高回报率鼠标不逐条整树重建；目标行数只在变化时更新状态，
/// 松手坐标补齐末段，不丢位移。
fn msg_fill_moved(info: PointerEventInfo) -> AppMsg {
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LAST_FILL_MOVE_MS: AtomicU64 = AtomicU64::new(0);
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let now_ms = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let last = LAST_FILL_MOVE_MS.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last) < 16 {
            return AppMsg::FillDragCoalesced;
        }
        LAST_FILL_MOVE_MS.store(now_ms, Ordering::Relaxed);
    }
    AppMsg::FillDragMoved(info.window_y)
}
fn msg_edit_var_name(s: Rc<str>) -> AppMsg {
    AppMsg::EditVarName(s.to_string())
}
fn msg_edit_formula(s: Rc<str>) -> AppMsg {
    AppMsg::EditFormula(s.to_string())
}
fn msg_edit_note(s: Rc<str>) -> AppMsg {
    AppMsg::EditNote(s.to_string())
}
fn msg_edit_count(s: Rc<str>) -> AppMsg {
    AppMsg::EditCount(s.to_string())
}
fn msg_edit_item_code(s: Rc<str>) -> AppMsg {
    AppMsg::EditItemCode(s.to_string())
}
fn msg_edit_item_feature(s: Rc<str>) -> AppMsg {
    AppMsg::EditItemFeature(s.to_string())
}
fn msg_edit_custom_code(s: Rc<str>) -> AppMsg {
    AppMsg::EditCustomCode(s.to_string())
}
fn msg_seg_manual_w(s: Rc<str>) -> AppMsg {
    AppMsg::EditSegManualW(s.to_string())
}
fn msg_seg_manual_h(s: Rc<str>) -> AppMsg {
    AppMsg::EditSegManualH(s.to_string())
}
fn msg_seg_manual_m3(s: Rc<str>) -> AppMsg {
    AppMsg::EditSegManualM3(s.to_string())
}
fn msg_seg_manual_note(s: Rc<str>) -> AppMsg {
    AppMsg::EditSegManualNote(s.to_string())
}
fn msg_seg_height(s: Rc<str>) -> AppMsg {
    AppMsg::EditSegHeight(s.to_string())
}
fn msg_seg_thickness(s: Rc<str>) -> AppMsg {
    AppMsg::EditSegThickness(s.to_string())
}
fn msg_pick_wall_height(s: Rc<str>) -> AppMsg {
    AppMsg::EditPickWallHeight(s.to_string())
}
fn msg_pick_wall_thickness(s: Rc<str>) -> AppMsg {
    AppMsg::EditPickWallThickness(s.to_string())
}
fn msg_wiz0(s: Rc<str>) -> AppMsg {
    AppMsg::EditWizardField(0, s.to_string())
}
fn msg_wiz1(s: Rc<str>) -> AppMsg {
    AppMsg::EditWizardField(1, s.to_string())
}
fn msg_wiz2(s: Rc<str>) -> AppMsg {
    AppMsg::EditWizardField(2, s.to_string())
}
fn msg_wiz3(s: Rc<str>) -> AppMsg {
    AppMsg::EditWizardField(3, s.to_string())
}
fn msg_wiz4(s: Rc<str>) -> AppMsg {
    AppMsg::EditWizardField(4, s.to_string())
}

/// 虚拟键码 -> 画布快捷键（WH_GETMESSAGE 钩子路径与画布焦点路径共用）
fn cad_key_action_from_vk(vk: i32) -> Option<CadKeyAction> {
    match vk {
        0x46 => Some(CadKeyAction::FitBody),       // F
        0x25 => Some(CadKeyAction::PanLeft),       // ←
        0x27 => Some(CadKeyAction::PanRight),      // →
        0x26 => Some(CadKeyAction::PanUp),         // ↑
        0x28 => Some(CadKeyAction::PanDown),       // ↓
        0xBB | 0x6B => Some(CadKeyAction::ZoomIn), // =/+ 与小键盘+
        0xBD | 0x6D => Some(CadKeyAction::ZoomOut),
        0x30 | 0x60 => Some(CadKeyAction::Reset), // 0
        0x1B => Some(CadKeyAction::Cancel),       // Esc
        _ => None,
    }
}
fn msg_canvas_click(info: PointerEventInfo) -> AppMsg {
    AppMsg::CadCanvasClicked(info.x, info.y)
}
fn msg_canvas_pressed(info: PointerEventInfo) -> AppMsg {
    AppMsg::CadPointerPressed(
        info.x,
        info.y,
        info.is_middle_button_pressed,
        info.window_x - info.x,
        info.window_y - info.y,
    )
}
fn msg_canvas_moved(info: PointerEventInfo) -> AppMsg {
    // beta.23 事件合并：拖拽中指针移动每帧（16ms）最多处理一次，
    // 中间事件丢弃（松手时按释放坐标补齐剩余增量，不丢位移）。
    // beta.25 悬停移动同样合并（33ms）：旧版悬停不合并，高回报率
    // 鼠标每秒上百条消息，每条都触发整树 view 重建（右栏列表+
    // Image 元素重建），是移动光标图像严重闪烁的主因。悬停只
    // 更新坐标/节流拾取，33ms 足够跟手。
    {
        let coalesce_ms: u64 = if info.is_left_button_pressed || info.is_middle_button_pressed {
            16
        } else {
            33
        };
        use std::sync::atomic::{AtomicU64, Ordering};
        static LAST_MOVE_MS: AtomicU64 = AtomicU64::new(0);
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let now_ms = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let last = LAST_MOVE_MS.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last) < coalesce_ms {
            return AppMsg::CadPointerCoalesced;
        }
        LAST_MOVE_MS.store(now_ms, Ordering::Relaxed);
    }
    AppMsg::CadPointerMoved(
        info.x,
        info.y,
        info.is_left_button_pressed,
        info.is_middle_button_pressed,
        info.window_x - info.x,
        info.window_y - info.y,
    )
}
fn msg_canvas_released(info: PointerEventInfo) -> AppMsg {
    AppMsg::CadPointerReleased(info.x, info.y)
}
fn msg_row_search(s: Rc<str>) -> AppMsg {
    AppMsg::EditRowSearch(s.to_string())
}
fn msg_meta0(s: Rc<str>) -> AppMsg {
    AppMsg::EditDrawingMeta(0, s.to_string())
}
fn msg_meta1(s: Rc<str>) -> AppMsg {
    AppMsg::EditDrawingMeta(1, s.to_string())
}
fn msg_meta2(s: Rc<str>) -> AppMsg {
    AppMsg::EditDrawingMeta(2, s.to_string())
}
fn msg_meta3(s: Rc<str>) -> AppMsg {
    AppMsg::EditDrawingMeta(3, s.to_string())
}
fn msg_meta4(s: Rc<str>) -> AppMsg {
    AppMsg::EditDrawingMeta(4, s.to_string())
}
fn msg_calib_meters(s: Rc<str>) -> AppMsg {
    AppMsg::EditCalibMeters(s.to_string())
}
fn msg_manual_scale(s: Rc<str>) -> AppMsg {
    AppMsg::EditManualScale(s.to_string())
}
fn msg_scope_floor(s: Rc<str>) -> AppMsg {
    AppMsg::EditScopeField(0, s.to_string())
}
fn msg_scope_height(s: Rc<str>) -> AppMsg {
    AppMsg::EditScopeField(1, s.to_string())
}
fn msg_scope_floor_count(s: Rc<str>) -> AppMsg {
    AppMsg::EditScopeField(2, s.to_string())
}
fn msg_mapping_new(s: Rc<str>) -> AppMsg {
    AppMsg::EditMappingField(usize::MAX, 0, s.to_string())
}

/// 手动描面积（鞋带公式，图纸单位² x scale² -> m²）；顶点 <3 返回 0
fn polygon_area_m2(pts: &[(f64, f64)], scale: f64) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..pts.len() {
        let (x1, y1) = pts[i];
        let (x2, y2) = pts[(i + 1) % pts.len()];
        sum += x1 * y2 - x2 * y1;
    }
    (sum * 0.5).abs() * scale * scale
}

/// beta.31 C4 空白工程：无示例行/图纸/量测，保留 core 默认工程
/// 参数与映射模板（自动算量/公式引用层高等仍可用）。示例工程
/// 即 core `ProjectDoc::default()`，只从「打开示例」进入。
fn blank_project_doc() -> ProjectDoc {
    let mut doc = ProjectDoc::default();
    doc.project_name = "未命名工程".into();
    doc.rows.clear();
    doc.drawings.clear();
    doc.measurements.clear();
    doc
}

/// beta.31 C2 代入值格式化：最多 expr_decimals 位小数、去尾零，
/// 至少保留一位小数（层高 3.0 不显示成 3）；负值加括号保优先级。
fn fmt_substituted_value(v: f64, decimals: u8) -> String {
    if !v.is_finite() {
        return format!("{v}");
    }
    let mut s = format!("{:.*}", decimals as usize, v);
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.push('0');
        }
    }
    if v < 0.0 { format!("({s})") } else { s }
}

/// beta.31 C2 表格公式列代入显示：把量测代号/工程参数/引用代码/
/// 内置常量替换为数值（如 `D01_M001*层高` → `13.758×3.0`），
/// fx 栏与选中行编辑框仍保留代号公式。注释 [..]/【..】/{..}
/// 原样保留；函数名（后跟左括号）不替换、只代入其参数；未知
/// 变量保留代号（与公式错误提示对应，不假装有值）。标识符
/// 扫描口径与 core formula tokenizer 一致（字母/_/非 ASCII 起，
/// 后续可含数字），避免把变量名子串误替换。
fn substituted_formula_display(formula: &str, vars: &HashMap<String, f64>, decimals: u8) -> String {
    fn is_ident_start(c: char) -> bool {
        c.is_alphabetic()
            || c == '_'
            || (!c.is_ascii()
                && !matches!(
                    c,
                    '（' | '）' | '×' | '÷' | '＋' | '－' | '，' | '．' | '【' | '】'
                ))
    }
    fn is_ident_continue(c: char) -> bool {
        is_ident_start(c) || c.is_ascii_digit()
    }
    let chars: Vec<char> = formula.chars().collect();
    let mut out = String::with_capacity(formula.len());
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        // 注释段原样保留（注释里的代号/数字不代入）
        let comment_end = match ch {
            '[' => Some(']'),
            '【' => Some('】'),
            '{' => Some('}'),
            _ => None,
        };
        if let Some(end) = comment_end {
            out.push(ch);
            i += 1;
            while i < chars.len() {
                out.push(chars[i]);
                let done = chars[i] == end;
                i += 1;
                if done {
                    break;
                }
            }
            continue;
        }
        if is_ident_start(ch) {
            let start = i;
            i += 1;
            while i < chars.len() && is_ident_continue(chars[i]) {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            // 函数调用：名称保留，参数在后续扫描中代入
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let is_call = j < chars.len() && matches!(chars[j], '(' | '（');
            match vars.get(&ident) {
                Some(&v) if !is_call => {
                    out.push_str(&fmt_substituted_value(v, decimals));
                }
                _ => out.push_str(&ident),
            }
            continue;
        }
        // 运算符显示与计算书习惯一致：* → ×、/ → ÷
        out.push(match ch {
            '*' | '＊' => '×',
            '/' | '／' => '÷',
            c => c,
        });
        i += 1;
    }
    out
}

/// beta.31 表头指针移动事件合并：拖拽中 16ms、悬停 33ms 内重复
/// 移动丢弃。旧版不合并，高回报率鼠标每秒上百条 ColDragMoved，
/// 每条都整树 view 重建（80 行表格+侧栏），消息处理跟不上产生
/// 速度、队列积压，列宽明显滞后于光标（不跟手主因之一）。
/// 丢弃中间事件不丢位移：拖宽按绝对坐标计算，松手坐标在
/// ColDragReleased 再补齐末段。
fn msg_col_moved(info: PointerEventInfo) -> AppMsg {
    let coalesce_ms: u64 = if info.is_left_button_pressed { 16 } else { 33 };
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static LAST_COL_MOVE_MS: AtomicU64 = AtomicU64::new(0);
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let now_ms = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let last = LAST_COL_MOVE_MS.load(Ordering::Relaxed);
        if now_ms.saturating_sub(last) < coalesce_ms {
            return AppMsg::ColDragCoalesced;
        }
        LAST_COL_MOVE_MS.store(now_ms, Ordering::Relaxed);
    }
    AppMsg::ColDragMoved(info.x, info.is_left_button_pressed)
}

fn dynamic_table_cols(w: &[f64; 11]) -> [GridLength; 11] {
    // beta.36 十列全 Pixel（公式列剩余宽已算成像素），beta.7
    // 扩十一列（部位插入编号后）：表头/行区同宽，列界与拖拽
    // 命中严格对齐；不再用 Star 让表头与 ScrollViewer 内行区
    // 各自分剩余宽。
    std::array::from_fn(|i| GridLength::Pixel(w[i]))
}

/// 扫描 PDF 手动量测占位图纸：空白网格画布（10000x6250 画布单位，
/// 与画布 960x600 同宽高比），无图片底图（OCR 需 PNG/JPG 底图）、不声称识别文字。
/// 用户对照原 PDF（另行打开）先两点校准比例，再用测长/描面积手动
/// 量测；网格层设为不可计量，不参与自动生成/构件汇总。
/// TODO(cad): 若 cad 层后续能把扫描 PDF 页渲染为底图并随
/// CadDocument 持久化，这里应改为带底图的图纸，描点与图面一一对应；
/// 当前只能按比例在空白网格上描，精度取决于用户对照描绘。
fn manual_sheet_document(source_name: &str) -> CadDocument {
    let (w, h) = (10000.0, 6250.0);
    let mut primitives = vec![CadPrimitive::Polyline {
        layer: "手动量测网格".into(),
        pts: vec![(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)],
        closed: true,
        color_idx: 8,
        block_instance: None,
    }];
    let mut x = 1000.0;
    while x < w {
        primitives.push(CadPrimitive::Line {
            layer: "手动量测网格".into(),
            x1: x,
            y1: 0.0,
            x2: x,
            y2: h,
            color_idx: 8,
            block_instance: None,
        });
        x += 1000.0;
    }
    let mut y = 1000.0;
    while y < h {
        primitives.push(CadPrimitive::Line {
            layer: "手动量测网格".into(),
            x1: 0.0,
            y1: y,
            x2: w,
            y2: y,
            color_idx: 8,
            block_instance: None,
        });
        y += 1000.0;
    }
    let mut layers = BTreeMap::new();
    layers.insert(
        "手动量测网格".to_string(),
        LayerStat {
            layer_name: "手动量测网格".into(),
            entity_count: primitives.len(),
            visible: true,
            semantic: LayerSemantic::NonQuantifiable,
            ..Default::default()
        },
    );
    CadDocument {
        display_name: format!("{source_name}（手动量测）"),
        source_sha256: String::new(),
        primitives,
        layers,
        bounds: (0.0, 0.0, w, h),
        view_bounds: Some((0.0, 0.0, w, h)),
        raw_entity_count: 0,
        diagnostics: ImportDiagnostics::default(),
        note: "扫描PDF手动量测：无图片底图（转 PNG/JPG 导入作底图后可 OCR 识别文字）；须先两点校准比例，再测长/描面积手动量测，数值待人工复核".into(),
        // 未校准前 1 画布单位暂按 1m 显示，单位名明确提示须校准，
        // 避免误把未校准数值当真实工程量入表。
        scale: 1.0,
        unit_source: UnitSource::Inferred,
        unit_label: "未校准".into(),
        insunits_code: None,
        block_instances: Vec::new(),
        text_items: Vec::new(),
        underlay: None,
    }
}

/// 来源列短文本：量测 id 优先，完整标签在公式区/详情显示
fn row_source_short(row: &CalcRow) -> String {
    if let Some(id) = &row.source_measurement_id {
        return id.clone();
    }
    if let Some(label) = &row.source_label {
        let t: String = label.chars().take(16).collect();
        return t;
    }
    if row.review_status == ReviewStatus::FormulaOnly {
        "仅公式".into()
    } else {
        "—".into()
    }
}

/// beta.34 备注列差异显示：备注原文含大量重复来源说明，表格里
/// 只留差异/待办段（待补/待核对/占位/未挂载/扣减口径等），
/// 完整来源说明在选中行 fx 详情里看；原文不改（导出/追溯不变）。
fn note_diff_display(note: &str) -> String {
    let keep_keys = [
        "待",
        "⚠",
        "未",
        "占位",
        "粗估",
        "请",
        "扣",
        "件数×",
        "净高",
        "挂载",
        "覆盖",
        "锁定",
        "井道",
        "桥接",
        "不计",
        "防重复",
        "只计一面",
        "人工",
    ];
    let drop_keys = [
        "[自动算量]",
        "[几何识别]",
        "来源图纸",
        "来源[",
        "重复生成",
        "单一自动算量",
        "候选为推定",
        "只作",
        "不参与小计",
        "本分部为分幅",
    ];
    let kept: Vec<&str> = note
        .split(['；', ';'])
        .map(str::trim)
        .filter(|seg| !seg.is_empty())
        .filter(|seg| !drop_keys.iter().any(|k| seg.contains(k)))
        .filter(|seg| keep_keys.iter().any(|k| seg.contains(k)))
        .collect();
    if kept.is_empty() {
        // 无差异段：手工备注短则原样，长来源串不占备注列
        let t = note.trim();
        if t.chars().count() <= 24 && !t.contains("[自动算量]") {
            t.to_string()
        } else {
            String::new()
        }
    } else {
        kept.join("；")
    }
}

/// 平法标注类型中文名（cad 层 RebarKind）
#[allow(unreachable_patterns)]
fn rebar_kind_label(kind: &RebarKind) -> &'static str {
    match kind {
        RebarKind::Longitudinal => "纵筋",
        RebarKind::Stirrup => "箍筋",
        RebarKind::MemberSection => "构件截面",
        RebarKind::Other => "其他",
        _ => "其他",
    }
}

/// 置信度归一到百分数（cad 层约定 0..=1；若已是百分数则原样）
fn rebar_confidence_pct(c: f64) -> f64 {
    if c <= 1.0 { c * 100.0 } else { c }
}

fn fmt_rebar_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// beta.9 几何识别计算行：量测来源 + 可读来源标签 + 楼层，一处组装
/// 避免各类型分支重复字段赋值（字段与 item_from_measurement 对齐）。
fn geo_row(
    name: String,
    formula: String,
    unit: &str,
    note: String,
    meas: &MeasurementRecord,
    floor: &str,
    source: String,
) -> CalcRow {
    let mut row: CalcRow =
        CalcRow::item_from_measurement(1, Specialty::Civil, name, formula, unit, note, meas);
    row.source_label = Some(source);
    row.floor = floor.to_string();
    // beta.7 部位默认带楼层（手填后重新生成不覆盖，见自动算量入口）
    if row.location.trim().is_empty() {
        row.location = floor.to_string();
    }
    row
}

/// 门窗规格宽归整：实测宽（m）按 50mm 归整为规格宽（mm，如 0.897m→900），
/// 宽度未知/无效返回 0（规格待定组）。门窗按规格尺寸以樘计量，不按面积结算。
fn spec_width_mm(width_m: f64) -> i64 {
    if width_m.is_finite() && width_m > 0.0 {
        (((width_m * 1000.0 / 50.0).round() as i64) * 50).max(50)
    } else {
        0
    }
}

/// 规格高（mm）：优先工程参数（门高/窗高，单位 m），未定义用占位默认值；
/// 返回 (规格高mm, 是否占位)。平面识别无高度，占位必须按实际改。
fn spec_height_mm(param_value_m: Option<f64>, default_mm: i64) -> (i64, bool) {
    match param_value_m {
        Some(v) if v.is_finite() && v > 0.0 => (((v * 1000.0 / 50.0).round() as i64) * 50, false),
        _ => (default_mm, true),
    }
}

/// 按规格宽分组计数：返回 (规格宽mm, 个数, 实测宽min m, 实测宽max m)，
/// 按规格宽升序、规格待定（0）排最后。每组生成一行樘数结算行。
fn group_spec_widths(widths_m: &[f64]) -> Vec<(i64, usize, f64, f64)> {
    let mut map: BTreeMap<i64, (usize, f64, f64)> = BTreeMap::new();
    for &w in widths_m {
        let key = spec_width_mm(w);
        let e = map.entry(key).or_insert((0, f64::INFINITY, 0.0));
        e.0 += 1;
        if w.is_finite() && w > 0.0 {
            e.1 = e.1.min(w);
            e.2 = e.2.max(w);
        }
    }
    let mut out: Vec<(i64, usize, f64, f64)> = map
        .into_iter()
        .map(|(k, (n, lo, hi))| (k, n, lo, hi))
        .collect();
    out.sort_by_key(|&(k, _, _, _)| if k == 0 { i64::MAX } else { k });
    out
}

/// 图层/图块名判门/窗（仅用于规格行命名与高度占位选择，判不出为「门窗」）。
fn door_window_kind_label(layer: &str, block_name: Option<&str>) -> &'static str {
    let t = format!("{} {}", layer, block_name.unwrap_or_default()).to_uppercase();
    if t.contains('窗') || t.contains("WINDOW") || t.contains("WIN") {
        "窗"
    } else if t.contains('门') || t.contains("DOOR") {
        "门"
    } else {
        "门窗"
    }
}

/// 几何候选勾选反馈统计（core 尚无反馈结构，app 侧先存 settings 目录
/// geo_feedback.json，与 settings.json 同目录）：按类型记接受/拒绝次数，
/// 据此微调下次扫描的默认勾选阈值。下标顺序 墙/柱/门/窗。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct GeoFeedbackStats {
    #[serde(default)]
    accepted: [u32; 4],
    #[serde(default)]
    rejected: [u32; 4],
}

impl GeoFeedbackStats {
    fn idx(kind: GeoKind) -> usize {
        match kind {
            GeoKind::Wall => 0,
            GeoKind::Column => 1,
            GeoKind::Door => 2,
            GeoKind::Window => 3,
        }
    }
    /// 默认勾选阈值：基准 60%；该类型反馈满 5 次后按接受率微调
    /// （接受率越高阈值越低、拒绝越多阈值越高），钳制在 50%–75%。
    fn threshold(&self, kind: GeoKind) -> f64 {
        let i = Self::idx(kind);
        let (a, r) = (self.accepted[i] as f64, self.rejected[i] as f64);
        if a + r < 5.0 {
            0.60
        } else {
            (0.60 + (0.5 - a / (a + r)) * 0.30).clamp(0.50, 0.75)
        }
    }
    /// 记录一次勾选决定；同一候选改主意时先撤销旧计数再记新计数，不重复累计。
    fn record(&mut self, kind: GeoKind, accepted: bool, previous: Option<bool>) {
        if previous == Some(accepted) {
            return;
        }
        let i = Self::idx(kind);
        if let Some(old) = previous {
            let bucket = if old {
                &mut self.accepted[i]
            } else {
                &mut self.rejected[i]
            };
            *bucket = bucket.saturating_sub(1);
        }
        if accepted {
            self.accepted[i] = self.accepted[i].saturating_add(1);
        } else {
            self.rejected[i] = self.rejected[i].saturating_add(1);
        }
    }
    fn total(&self) -> u32 {
        self.accepted.iter().sum::<u32>() + self.rejected.iter().sum::<u32>()
    }
    /// 反馈与当前阈值摘要（状态栏/几何面板展示用），无反馈返回空串。
    fn summary_text(&self) -> String {
        if self.total() == 0 {
            return String::new();
        }
        let mut parts: Vec<String> = Vec::new();
        for kind in [
            GeoKind::Wall,
            GeoKind::Column,
            GeoKind::Door,
            GeoKind::Window,
        ] {
            let i = Self::idx(kind);
            if self.accepted[i] + self.rejected[i] > 0 {
                parts.push(format!(
                    "{}接受{}/拒绝{}·阈值{:.0}%",
                    kind.label(),
                    self.accepted[i],
                    self.rejected[i],
                    self.threshold(kind) * 100.0
                ));
            }
        }
        format!("勾选反馈：{}", parts.join("，"))
    }
}

fn geo_feedback_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("squirrel_qty")
        .join("geo_feedback.json")
}

fn load_geo_feedback() -> GeoFeedbackStats {
    std::fs::read_to_string(geo_feedback_path())
        .ok()
        .and_then(|t| serde_json::from_str::<GeoFeedbackStats>(&t).ok())
        .unwrap_or_default()
}

fn save_geo_feedback(stats: &GeoFeedbackStats) {
    let path = geo_feedback_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(stats) {
        let _ = std::fs::write(&path, json);
    }
}

struct ThemePalette {
    canvas_bg: Color,
    sidebar_bg: Color,
    surface_bg: Color,
    header_bg: Color,
    toolbar_bg: Color,
    btn_bg: Color,
    btn_active_bg: Color,
    /// v1.3.0-beta.1 按钮悬停/按下反馈色（resource_overrides 覆盖
    /// WinUI ButtonBackgroundPointerOver/Pressed，松开自动恢复）
    btn_hover_bg: Color,
    btn_pressed_bg: Color,
    /// 选中/激活档（浅色 #DBEAFE 底 + #93C5FD 边 + #1D4ED8 字；
    /// 深色对应深蓝底/亮蓝边/浅蓝字，不用深蓝满色白字）
    sel_bg: Color,
    sel_border: Color,
    sel_text: Color,
    sel_hover_bg: Color,
    sel_pressed_bg: Color,
    /// 主 CTA 档（浅色 1px #2563EB 描边 + #DBEAFE 底 + #1E40AF
    /// 加粗字；深色对应亮蓝描边/深蓝底/浅蓝字）
    cta_bg: Color,
    cta_border: Color,
    cta_text: Color,
    cta_hover_bg: Color,
    cta_pressed_bg: Color,
    /// 危险档 hover（浅色 #FEE2E2 底 + #DC2626 字；深色对应）
    danger_hover_bg: Color,
    danger_pressed_bg: Color,
    danger_text: Color,
    /// beta.9 柔和边框：危险 hover 边/保存未保存强调边
    /// （降饱和，不再用实红/实蓝粗框）
    danger_border: Color,
    emphasis_border: Color,
    /// 琥珀提示条（未选中目标分部/双扣提醒；浅色
    /// #FFFBEB 底 + #F59E0B 边 + #B45309 字，公式检查
    /// 警告档同色）
    amber_bg: Color,
    amber_border: Color,
    amber_text: Color,
    /// beta.5 公式检查结果档：错误浅红/红边/红字、无问题
    /// 普通底 + 绿 ✓（警告档复用琥珀三色）
    check_err_bg: Color,
    check_err_border: Color,
    check_err_text: Color,
    check_warn_hover_bg: Color,
    check_ok_text: Color,
    /// beta.5 模板抽屉目标分部信息条（去按钮化：浅灰底 +
    /// 左 3px 蓝竖条 + 深灰字；未选复用琥珀三色）
    info_bg: Color,
    info_bar: Color,
    info_text: Color,
    /// 列表项 hover 极淡灰（公式模板选中项除外，选中保持浅蓝）
    list_hover_bg: Color,
    row_even: Color,
    row_odd: Color,
    row_sel: Color,
    sel_bar: Color,
    grp0_bg: Color,
    grp1_bg: Color,
    grp2_bg: Color,
    grid_line: Color,
    border: Color,
    text_pri: Color,
    text_mut: Color,
    text_acc: Color,
    text_qty: Color,
    warn: Color,
    /// 1.3.0 禁用字色（浅 #A3ACBB / 深 #6B7686）
    disabled_text: Color,
}

impl ThemePalette {
    fn for_mode(is_dark: bool) -> Self {
        if is_dark {
            Self {
                canvas_bg: Color::argb(255, 22, 24, 29),
                sidebar_bg: Color::argb(255, 27, 30, 37),
                surface_bg: Color::argb(255, 29, 32, 39),
                header_bg: Color::argb(255, 35, 39, 48),
                toolbar_bg: Color::argb(255, 28, 31, 38),
                btn_bg: Color::argb(255, 42, 48, 60),
                // 激活档=选中浅蓝的深色对应（深蓝底，非满色白字）
                btn_active_bg: Color::argb(255, 30, 46, 82),
                btn_hover_bg: Color::argb(255, 53, 62, 77),
                btn_pressed_bg: Color::argb(255, 66, 78, 97),
                // beta.9 精细化：选中边降饱和、hover/pressed 平滑阶梯
                sel_bg: Color::argb(255, 30, 46, 82),
                sel_border: Color::argb(255, 91, 140, 255),
                sel_text: Color::argb(255, 169, 194, 255),
                sel_hover_bg: Color::argb(255, 36, 54, 94),
                sel_pressed_bg: Color::argb(255, 46, 68, 112),
                cta_bg: Color::argb(255, 47, 107, 255),
                cta_border: Color::argb(255, 47, 107, 255),
                cta_text: Color::argb(255, 255, 255, 255),
                cta_hover_bg: Color::argb(255, 36, 86, 230),
                cta_pressed_bg: Color::argb(255, 29, 73, 201),
                danger_hover_bg: Color::argb(255, 74, 35, 32),
                danger_pressed_bg: Color::argb(255, 92, 43, 39),
                danger_text: Color::argb(255, 242, 184, 181),
                danger_border: Color::argb(255, 74, 35, 32),
                emphasis_border: Color::argb(255, 91, 140, 255),
                amber_bg: Color::argb(255, 69, 26, 3),
                amber_border: Color::argb(255, 180, 83, 9), // beta.9 降饱和
                amber_text: Color::argb(255, 252, 211, 77),
                check_err_bg: Color::argb(255, 69, 10, 10), // #450A0A
                check_err_border: Color::argb(255, 185, 28, 28), // beta.9 柔和
                check_err_text: Color::argb(255, 252, 165, 165), // #FCA5A5
                check_warn_hover_bg: Color::argb(255, 120, 53, 15), // #78350F
                check_ok_text: Color::argb(255, 74, 222, 128), // #4ADE80
                info_bg: Color::argb(255, 31, 41, 55),      // #1F2937
                info_bar: Color::argb(255, 96, 165, 250),   // #60A5FA
                info_text: Color::argb(255, 203, 213, 225), // #CBD5E1
                list_hover_bg: Color::argb(255, 42, 47, 57),
                row_even: Color::argb(255, 29, 32, 39),
                row_odd: Color::argb(255, 33, 37, 45),
                row_sel: Color::argb(255, 30, 50, 82),
                sel_bar: Color::argb(255, 96, 165, 250),
                grp0_bg: Color::argb(255, 35, 43, 56),
                grp1_bg: Color::argb(255, 32, 38, 49),
                grp2_bg: Color::argb(255, 30, 35, 44),
                grid_line: Color::argb(255, 48, 55, 68),
                border: Color::argb(255, 56, 64, 78),
                text_pri: Color::argb(255, 231, 236, 244),
                text_mut: Color::argb(255, 148, 160, 178),
                text_acc: Color::argb(255, 118, 178, 255),
                text_qty: Color::argb(255, 231, 236, 244),
                warn: Color::argb(255, 251, 191, 36),
                disabled_text: Color::argb(255, 107, 118, 134),
            }
        } else {
            // v1.3.0-beta.1 浅色加深：主背景/面板/表格底整体下压
            // 一档蓝灰（不再偏白刺眼），层次仍可区分：画布最深 <
            // 侧栏/工具栏 < 卡片面 < 表格偶行；分组行逐级变浅；
            // 文字色同步加深保对比，不灰蒙蒙。深色主题不动。
            Self {
                canvas_bg: Color::argb(255, 243, 243, 243),  // #F3F3F3,
                sidebar_bg: Color::argb(255, 248, 249, 250), // #F8F9FA,
                surface_bg: Color::argb(255, 255, 255, 255),
                header_bg: Color::argb(255, 241, 243, 245), // #F1F3F5,
                toolbar_bg: Color::argb(255, 255, 255, 255), // #FFFFFF,
                btn_bg: Color::argb(255, 238, 241, 246),    // #EEF1F6 次按钮
                // 激活档浅蓝底 #DBEAFE（与普通底拉开，不再同色）
                btn_active_bg: Color::argb(255, 230, 237, 255), // #E6EDFF
                btn_hover_bg: Color::argb(255, 223, 229, 239),  // #DFE5EF
                btn_pressed_bg: Color::argb(255, 201, 211, 228), // #C9D3E4
                // beta.9 精细化（方案A基调不变）：选中底更淡
                // #EFF6FF、边框降饱和浅一号 #BFDBFE、hover/
                // pressed 平滑阶梯，不再浅蓝底+粗蓝边
                sel_bg: Color::argb(255, 230, 237, 255), // #E6EDFF
                sel_border: Color::argb(255, 36, 86, 230), // #2456E6
                sel_text: Color::argb(255, 29, 70, 191), // #1D46BF
                sel_hover_bg: Color::argb(255, 234, 240, 255), // #EAF0FF
                sel_pressed_bg: Color::argb(255, 207, 220, 255), // #CFDCFF
                cta_bg: Color::argb(255, 36, 86, 230),   // #2456E6
                cta_border: Color::argb(255, 36, 86, 230), // #2456E6
                cta_text: Color::argb(255, 255, 255, 255),
                cta_hover_bg: Color::argb(255, 29, 73, 201), // #1D49C9
                cta_pressed_bg: Color::argb(255, 22, 58, 158), // #163A9E
                danger_hover_bg: Color::argb(255, 253, 236, 234), // #FDECEA
                danger_pressed_bg: Color::argb(255, 248, 211, 207), // #F8D3CF
                danger_text: Color::argb(255, 179, 38, 30),  // #B3261E
                danger_border: Color::argb(255, 253, 236, 234),
                emphasis_border: Color::argb(255, 36, 86, 230), // #2456E6
                amber_bg: Color::argb(255, 255, 251, 235),      // #FFFBEB
                amber_border: Color::argb(255, 252, 211, 77),   // #FCD34D beta.9 不黄边粗框
                amber_text: Color::argb(255, 180, 83, 9),       // #B45309
                check_err_bg: Color::argb(255, 254, 242, 242),  // #FEF2F2
                check_err_border: Color::argb(255, 252, 165, 165), // #FCA5A5 beta.9 柔和
                check_err_text: Color::argb(255, 220, 38, 38),  // #DC2626
                check_warn_hover_bg: Color::argb(255, 254, 243, 199), // #FEF3C7
                check_ok_text: Color::argb(255, 22, 163, 74),   // #16A34A
                info_bg: Color::argb(255, 241, 245, 249),       // #F1F5F9
                info_bar: Color::argb(255, 37, 99, 235),        // #2563EB
                info_text: Color::argb(255, 51, 65, 85),        // #334155
                list_hover_bg: Color::argb(255, 233, 236, 239), // #E9ECEF
                row_even: Color::argb(255, 255, 255, 255),
                row_odd: Color::argb(255, 250, 250, 251), // #FAFAFB,
                row_sel: Color::argb(255, 239, 246, 255), // #EFF6FF beta.9 整行淡底,
                sel_bar: Color::argb(255, 37, 99, 235),   // #2563EB,
                grp0_bg: Color::argb(255, 237, 242, 247), // #EDF2F7,
                grp1_bg: Color::argb(255, 245, 247, 250), // #F5F7FA,
                grp2_bg: Color::argb(255, 250, 250, 251), // #FAFAFB,
                grid_line: Color::argb(255, 229, 231, 235), // #E5E7EB,
                border: Color::argb(255, 209, 213, 219),  // #D1D5DB,
                text_pri: Color::argb(255, 31, 41, 55),   // #1F2937
                text_mut: Color::argb(255, 107, 114, 128), // #6B7280,
                text_acc: Color::argb(255, 29, 78, 216),
                text_qty: Color::argb(255, 31, 41, 55), // #1F2937 不抢蓝,
                warn: Color::argb(255, 180, 83, 9),
                disabled_text: Color::argb(255, 163, 172, 187), // #A3ACBB
            }
        }
    }
}

/// v1.3.0-beta.1 按钮点击反馈：经 WinUI 资源覆盖给每个 Button
/// 悬停（PointerOver）/按下（Pressed）底色，松开由模板视觉状态
/// 自动恢复常态底色——按下明显变色、松开恢复、不满色常驻，
/// 浅/深色都醒目。windows-reactor Button 无 pressed/hover 事件，
/// 资源键覆盖是原生路径（真机未验证：若模板未取资源键则无反馈，
/// 不影响点击功能）。全应用 Button::new().resource_overrides(btn_feedback(&pal)) 统一挂此覆盖，
/// 表格行透明按钮单独用半透明版（见 instant_select_row）。
fn btn_feedback(pal: &ThemePalette) -> ResourceOverrides {
    btn_feedback_variant(
        pal.btn_hover_bg,
        pal.btn_pressed_bg,
        pal.btn_hover_bg,
        Some(pal.btn_bg),
        Some(pal.btn_bg),
    )
}

/// 选中/激活档反馈：常态 1px 选中边（ButtonBorderBrush 资源键，
/// WinUI Button 模板边框厚 1，windows-reactor Button 无
/// border_brush 方法，描边只能经资源覆盖，与 hover 同机制），
/// hover 略深一档浅蓝、按下再深，松开恢复选中底。
fn btn_feedback_sel(pal: &ThemePalette) -> ResourceOverrides {
    // beta.3 根修：常态底也写进 ButtonBackground 资源键，
    // 选中底不被模板常态/hover/pressed 资源冲回背景色
    btn_feedback_variant(
        pal.sel_hover_bg,
        pal.sel_pressed_bg,
        pal.sel_border,
        Some(pal.sel_border),
        Some(pal.sel_bg),
    )
}

/// 主 CTA 档反馈：常态/hover/按下恒 1px CTA 描边
/// （浅色 #2563EB），hover/按下底色逐级加深浅蓝。
fn btn_feedback_cta(pal: &ThemePalette) -> ResourceOverrides {
    // beta.9 主 CTA 边框与底同色（常态 cta_border=cta_bg，
    // hover/pressed 边随底加深），不出现双线描边
    btn_feedback_variant(
        pal.cta_hover_bg,
        pal.cta_pressed_bg,
        pal.cta_hover_bg,
        Some(pal.cta_border),
        Some(pal.cta_bg),
    )
}

/// 危险档反馈：hover 浅红底（#FEE2E2）+ 红边，按下深一档；
/// 红字由内容 TextBlock danger_text 保证（资源前景色盖不住
/// 已显式设色的内容文字）。
fn btn_feedback_danger(pal: &ThemePalette) -> ResourceOverrides {
    // beta.9 hover 边柔和浅红，不再实红粗框
    btn_feedback_variant(
        pal.danger_hover_bg,
        pal.danger_pressed_bg,
        pal.danger_border,
        None,
        None,
    )
}

/// 保存有未保存修改档（beta.9 精细化）：淡蓝底 sel_bg
/// + 1px emphasis_border（浅 #93C5FD）+ sel_text 字 + ●，
/// 与导出 Excel 实心蓝 CTA 错开，不再实蓝粗边。
fn btn_feedback_save_dirty(pal: &ThemePalette) -> ResourceOverrides {
    btn_feedback_variant(
        pal.sel_hover_bg,
        pal.sel_pressed_bg,
        pal.emphasis_border,
        Some(pal.emphasis_border),
        Some(pal.sel_bg),
    )
}

/// beta.5 普通白底档：常态底/边锁定（浅色 #FFFFFF/#D1D5DB），
/// 保存无修改、公式检查未检查/无问题用。
fn btn_feedback_plain(pal: &ThemePalette) -> ResourceOverrides {
    btn_feedback_variant(
        pal.btn_hover_bg,
        pal.btn_pressed_bg,
        pal.btn_hover_bg,
        Some(pal.btn_bg),
        Some(pal.btn_bg),
    )
}

/// beta.5 结果着色档（公式检查错误/警告）：常态底/边锁定为
/// 结果色，hover/按下加深一档，松开恢复结果色。
fn btn_feedback_tint(bg: Color, border: Color, hover: Color, pressed: Color) -> ResourceOverrides {
    btn_feedback_variant(hover, pressed, border, Some(border), Some(bg))
}

/// 列表项反馈（公式模板）：未选中 hover 极淡灰、按下浅蓝；
/// 选中走选中档（hover 保持浅蓝系，不被灰盖掉）。
fn btn_feedback_list(pal: &ThemePalette, selected: bool) -> ResourceOverrides {
    if selected {
        btn_feedback_sel(pal)
    } else {
        btn_feedback_variant(
            pal.list_hover_bg,
            pal.sel_pressed_bg,
            pal.border,
            None,
            None,
        )
    }
}

/// 遮罩按钮：常态/悬停/按下同色无边框，避免模板悬停底色盖住界面
fn btn_feedback_mask(color: Color) -> ResourceOverrides {
    btn_feedback_variant(
        color,
        color,
        Color::transparent(),
        Some(Color::transparent()),
        Some(color),
    )
}

fn btn_feedback_variant(
    hover: Color,
    pressed: Color,
    border_state: Color,
    border_normal: Option<Color>,
    bg_normal: Option<Color>,
) -> ResourceOverrides {
    // 每帧 view 重建 180+ 按钮：按反馈色缓存 ResourceOverrides
    // （内部 Rc，克隆廉价），主题切换颜色变化自动重建
    thread_local! {
        static CACHE: std::cell::RefCell<
            Vec<((Color, Color, Color, Option<Color>, Option<Color>), ResourceOverrides)>,
        > = const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = (hover, pressed, border_state, border_normal, bg_normal);
    if let Some(hit) = CACHE.with(|c| {
        c.borrow()
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone())
    }) {
        return hit;
    }
    let mut built = ResourceOverrides::new()
        // beta.9 圆角统一 6（ControlCornerRadius 资源键；
        // 模板若未取此键则保持系统默认，不影响功能，真机未验证）
        .set("ControlCornerRadius", CornerRadius::uniform(6.0))
        .set("ButtonBackgroundPointerOver", hover)
        .set("ButtonBackgroundPressed", pressed)
        .set("ButtonBorderBrushPointerOver", border_state)
        .set("ButtonBorderBrushPressed", border_state)
        .set("SubtleButtonBackgroundPointerOver", hover)
        .set("SubtleButtonBackgroundPressed", pressed)
        .set("ButtonForegroundDisabled", Color::argb(255, 163, 172, 187))
        .set("ButtonBackgroundDisabled", Color::transparent())
        .set("ButtonBorderBrushDisabled", Color::transparent());
    if let Some(b) = border_normal {
        built = built.set("ButtonBorderBrush", b);
    }
    if let Some(bg) = bg_normal {
        // 常态底锁定：模板 Normal 态取资源键时也保持选中/普通底，
        // 不恢复成与背景同色（beta.2 选中看不清根源之一）
        built = built
            .set("ButtonBackground", bg)
            .set("SubtleButtonBackground", bg);
    }
    CACHE.with(|c| c.borrow_mut().push((key, built.clone())));
    built
}

/// 复选框/开关统一符号：选中「✓ 标签」，未选中全角空格占位
/// 对齐（不再用 ☑/☐，其在 Windows 上可能以彩色 emoji 呈现）。
fn check_label(checked: bool, label: &str) -> String {
    if checked {
        format!("☑ {label}")
    } else {
        format!("☐ {label}")
    }
}

/// 本段已自动扣明细：优先读段记录 `auto_deductions`（core
/// 生成时写入，含分摊标记/来源键）；旧工程段记录无明细时退回
/// 解析逐笔行公式 `-X[扣…]` 项（无分摊/来源键信息）。
fn seg_auto_deductions(seg: &WallSegmentRecord, formula: &str) -> Vec<(String, f64)> {
    if !seg.auto_deductions.is_empty() {
        return seg
            .auto_deductions
            .iter()
            .filter(|d| d.amount_m3 > 1e-9)
            .map(|d| {
                let keys = if d.source_keys.is_empty() {
                    String::new()
                } else {
                    format!("［{}］", d.source_keys.join("、"))
                };
                (
                    format!(
                        "{}{}（{}）",
                        d.kind.label(),
                        keys,
                        if d.apportioned { "分摊" } else { "本段" }
                    ),
                    d.amount_m3,
                )
            })
            .collect();
    }
    let mut out = Vec::new();
    let bytes = formula.as_bytes();
    let mut i = 0usize;
    while i < formula.len() {
        if bytes[i] == b'-' {
            let rest = &formula[i + 1..];
            let num_len = rest
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(rest.len());
            if num_len > 0 && rest[num_len..].starts_with("[扣") {
                if let Some(close) = rest[num_len..].find(']') {
                    let tag = &rest[num_len + 1..num_len + close];
                    if let Ok(v) = rest[..num_len].parse::<f64>() {
                        if v > 1e-9 {
                            let label = if tag.contains("构造柱") {
                                "构造柱"
                            } else if tag.contains("门窗洞口") {
                                "门窗洞口"
                            } else if tag.contains("柱重叠") {
                                "柱重叠"
                            } else {
                                tag.trim_start_matches('扣')
                            };
                            out.push((label.to_string(), v));
                        }
                    }
                    i += 1 + num_len + close + 1;
                    continue;
                }
            }
        }
        i += formula[i..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
    }
    out
}

/// 人工扣减类型（段卡选择，与 core ManualDeductionKind 对应）：
/// 落盘 `manual_deduction_kind` + 来源键 `manual_deduction_source_key`。
const SEG_MANUAL_TYPES: [&str; 3] = ["构造柱", "门窗", "其他"];

fn seg_manual_kind(type_idx: u8) -> ManualDeductionKind {
    match type_idx {
        0 => ManualDeductionKind::TieColumn,
        1 => ManualDeductionKind::DoorWindow,
        _ => ManualDeductionKind::Other,
    }
}

fn seg_manual_type_idx(kind: ManualDeductionKind, note: &str) -> u8 {
    match kind {
        ManualDeductionKind::TieColumn => 0,
        ManualDeductionKind::DoorWindow => 1,
        // 旧数据 kind 默认其他时，兼容说明【类型】前缀
        ManualDeductionKind::Other => {
            let t = note.trim_start();
            if t.starts_with("【构造柱】") {
                0
            } else if t.starts_with("【门窗】") {
                1
            } else {
                2
            }
        }
    }
}

/// 状态栏短提示截断：不吞括号——截断点落在未闭合的（…内时，
/// 退到该左括号之前再加省略号，避免半截括号文案。
fn status_hint_truncate(text: &str, max_chars: usize) -> String {
    let t: String = text.chars().take(max_chars).collect();
    if t.chars().count() >= text.chars().count() {
        return t;
    }
    let mut cut = t.clone();
    for (open, close) in [('（', '）'), ('(', ')')] {
        if let Some(pos) = cut.rfind(open) {
            if !cut[pos..].contains(close) {
                cut.truncate(pos);
            }
        }
    }
    format!("{}…", cut.trim_end())
}

fn round_card(
    bg: Color,
    border: Color,
    pad: Thickness,
    radius: f64,
    inner: impl Into<View>,
) -> Grid {
    Grid::new().children((
        Border::new()
            .background(Brush::Solid(bg))
            .border_brush(Brush::Solid(border))
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(radius)),
        StackPanel::new().margin(pad).children((inner.into(),)),
    ))
}

fn round_stretch(bg: Color, border: Color, pad: Thickness, radius: f64, inner: Grid) -> Grid {
    Grid::new().children((
        Border::new()
            .background(Brush::Solid(bg))
            .border_brush(Brush::Solid(border))
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(radius)),
        inner.margin(pad),
    ))
}

fn btn_txt(label: &str, color: Color) -> TextBlock {
    // 单行省略：行高/列宽拖拽变小时裁剪而非溢出重叠到相邻行
    TextBlock::new()
        .text(label)
        .foreground(Brush::Solid(color))
        .font_size(12.5)
        .text_wrapping(TextWrapping::NoWrap)
        .text_trimming(TextTrimming::CharacterEllipsis)
        .max_lines(1)
}

/// 主 CTA 文字：加粗（B4/C3 规范）。
fn btn_txt_bold(label: &str, color: Color) -> TextBlock {
    btn_txt(label, color).font_weight(FontWeight::BOLD)
}

fn btn_txt_small(label: &str, color: Color) -> TextBlock {
    TextBlock::new()
        .text(label)
        .foreground(Brush::Solid(color))
        .font_size(11.5)
        .text_wrapping(TextWrapping::NoWrap)
        .text_trimming(TextTrimming::CharacterEllipsis)
        .max_lines(1)
}

/// 主题同步的输入框：背景/边框随调色板，文字色由窗口 RequestedTheme
/// （view 中 window_visuals().theme 同帧设置）驱动原生控件，深浅切换无中间态。
fn themed_text_box(pal: &ThemePalette) -> TextBox {
    TextBox::new()
        .background(Brush::Solid(pal.surface_bg))
        .border_brush(Brush::Solid(pal.border))
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(4.0))
        .min_height(0.0)
}

fn lined_cell(
    col: i32,
    text: &str,
    fg: Color,
    align: HorizontalAlignment,
    line: Color,
    right_line: bool,
) -> Grid {
    let tb = TextBlock::new()
        .text(text)
        .foreground(Brush::Solid(fg))
        .font_size(12.5)
        // 单行省略裁剪：行高拖到下限、列宽拖窄时不换行撑高、不溢出重叠
        .text_wrapping(TextWrapping::NoWrap)
        .text_trimming(TextTrimming::CharacterEllipsis)
        .max_lines(1)
        .horizontal_alignment(align)
        .vertical_alignment(VerticalAlignment::Center)
        .margin(Thickness::new(8.0, 0.0, 8.0, 0.0));
    if right_line {
        Grid::new().grid_column(col).children((
            tb,
            Border::new()
                .background(Brush::Solid(line))
                .width(1.0)
                .horizontal_alignment(HorizontalAlignment::Right),
        ))
    } else {
        Grid::new().grid_column(col).children((tb,))
    }
}

/// 1.3.0 状态圆点：橙待核对、蓝已核对，手动覆盖紫、错误红、
/// 仅公式灰；8px 圆点不带文字，文字见 fx 状态区/状态栏
/// （windows-reactor 无 tooltip API）。
fn status_lamp_color(status: ReviewStatus) -> Color {
    match status {
        ReviewStatus::Verified => Color::argb(255, 36, 86, 230),
        ReviewStatus::Pending => Color::argb(255, 245, 158, 11),
        ReviewStatus::ManualOverride => Color::argb(255, 124, 58, 237),
        ReviewStatus::Error => Color::argb(255, 179, 38, 30),
        ReviewStatus::FormulaOnly => Color::argb(255, 163, 172, 187),
    }
}
fn status_lamp_view(status: ReviewStatus, locked: bool) -> StackPanel {
    let c = status_lamp_color(status);
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(3.0)
        .horizontal_alignment(HorizontalAlignment::Center)
        .vertical_alignment(VerticalAlignment::Center)
        .children((
            Border::new()
                .background(Brush::Solid(c))
                .width(8.0)
                .height(8.0)
                .corner_radius(CornerRadius::uniform(4.0))
                .vertical_alignment(VerticalAlignment::Center),
            TextBlock::new()
                .text(if locked { "🔒" } else { "" })
                .font_size(10.0)
                .text_wrapping(TextWrapping::NoWrap)
                .vertical_alignment(VerticalAlignment::Center),
        ))
}

/// beta.7 不计徽标：灰底灰字小 chip，与状态灯并排显示；
/// 不计行同时整行灰字（windows-reactor TextBlock 无删除线
/// API，灰字+徽标为视觉标记）。
fn exclude_badge(pal: &ThemePalette) -> Border {
    Border::new()
        .background(Brush::Solid(pal.btn_hover_bg))
        .border_brush(Brush::Solid(pal.border))
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(3.0))
        .padding(Thickness::new(4.0, 0.0, 4.0, 0.0))
        .vertical_alignment(VerticalAlignment::Center)
        .content(
            TextBlock::new()
                .text("不计")
                .foreground(Brush::Solid(pal.text_mut))
                .font_size(11.0)
                .text_wrapping(TextWrapping::NoWrap),
        )
}

/// 状态灯 +（不计徽标）横排，状态列单元格共用。
fn status_cell_view(
    status: ReviewStatus,
    locked: bool,
    excluded: bool,
    pal: &ThemePalette,
) -> View {
    if excluded {
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Center)
            .children((status_lamp_view(status, locked), exclude_badge(pal)))
            .into()
    } else {
        status_lamp_view(status, locked).into()
    }
}

/// beta.9 左树节点行（项目根/文件夹/计算表/分部共用）：
/// 展开/折叠三角 + 缩进 + 左侧连接线感竖线 + 选中整行
/// 淡底（row_sel）+ 3px 选中条。三角与标签是两个独立
/// 透明按钮（点三角只折叠、点标签只选中/双击改名）。
fn tree_node_row(
    pal: &ThemePalette,
    indent: f64,
    selected: bool,
    triangle: Option<(bool, Callback<()>)>,
    label: String,
    bold: bool,
    on_click: Callback<()>,
) -> View {
    let hover = ResourceOverrides::new()
        .set(
            "ButtonBackgroundPointerOver",
            Color::argb(36, pal.sel_bar.r, pal.sel_bar.g, pal.sel_bar.b),
        )
        .set(
            "ButtonBackgroundPressed",
            Color::argb(72, pal.sel_bar.r, pal.sel_bar.g, pal.sel_bar.b),
        );
    let mut layers: Vec<View> = vec![
        Border::new()
            .background(Brush::Solid(if selected {
                pal.row_sel
            } else {
                pal.surface_bg
            }))
            .into(),
    ];
    if indent > 12.0 {
        // 缩进连接线感：父级位置一条淡竖线
        layers.push(
            Border::new()
                .background(Brush::Solid(pal.grid_line))
                .width(1.0)
                .horizontal_alignment(HorizontalAlignment::Left)
                .margin(Thickness::new(indent - 10.0, 0.0, 0.0, 0.0))
                .into(),
        );
    }
    if selected {
        layers.push(
            Border::new()
                .background(Brush::Solid(pal.sel_bar))
                .width(3.0)
                .horizontal_alignment(HorizontalAlignment::Left)
                .into(),
        );
    }
    let tri_view: View = match triangle {
        Some((expanded, cb)) => Button::new()
            .resource_overrides(hover.clone())
            .padding(Thickness::uniform(0.0))
            .min_height(0.0)
            .background(Brush::Solid(Color::transparent()))
            .content(btn_txt_small(
                if expanded { "▼" } else { "▶" },
                pal.text_mut,
            ))
            .on_click(cb)
            .grid_column(1)
            .into(),
        None => Grid::new().grid_column(1).into(),
    };
    let label_tb = TextBlock::new()
        .text(label)
        .foreground(Brush::Solid(if selected {
            pal.sel_text
        } else {
            pal.text_pri
        }))
        .font_size(13.0)
        .text_wrapping(TextWrapping::NoWrap)
        .text_trimming(TextTrimming::CharacterEllipsis)
        .max_lines(1)
        .vertical_alignment(VerticalAlignment::Center);
    let label_tb = if bold || selected {
        label_tb.font_weight(FontWeight::BOLD)
    } else {
        label_tb
    };
    layers.push(
        Grid::new()
            .columns([
                GridLength::Pixel(indent),
                GridLength::Pixel(24.0),
                GridLength::Star(1.0),
            ])
            .children((
                Grid::new().grid_column(0),
                tri_view,
                Button::new()
                    .resource_overrides(hover)
                    .padding(Thickness::new(2.0, 0.0, 4.0, 0.0))
                    .min_height(0.0)
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .horizontal_content_alignment(HorizontalAlignment::Left)
                    .background(Brush::Solid(Color::transparent()))
                    .content(label_tb)
                    .on_click(on_click)
                    .grid_column(2),
            ))
            .into(),
    );
    layers.push(
        Border::new()
            .background(Brush::Solid(pal.grid_line))
            .height(1.0)
            .vertical_alignment(VerticalAlignment::Bottom)
            .into(),
    );
    Grid::new()
        .height(30.0)
        .min_height(30.0)
        .max_height(30.0)
        .children(layers)
        .into()
}

fn instant_select_row(
    bg: Color,
    is_sel: bool,
    sel_bar: Color,
    line: Color,
    h: f64,
    inner: Grid,
    on_click: Callback<()>,
) -> Grid {
    // 行盒高度精确锁定（height=min=max）：拖拽改行高时内容裁剪在行内，
    // 不再因 Button 默认最小高/文字溢出而压缩重叠到相邻行
    let h = h.max(24.0);
    let inner = inner.height(h).min_height(h).max_height(h);
    let mut children: Vec<View> = vec![Border::new().background(Brush::Solid(bg)).into()];
    if is_sel {
        children.push(
            Border::new()
                .background(Brush::Solid(sel_bar))
                .width(3.0)
                .horizontal_alignment(HorizontalAlignment::Left)
                .into(),
        );
    }
    children.push(
        // 表格行透明按钮：半透明悬停/按下反馈，不遮行底色/文字
        Button::new()
            .resource_overrides(
                ResourceOverrides::new()
                    .set(
                        "ButtonBackgroundPointerOver",
                        Color::argb(56, sel_bar.r, sel_bar.g, sel_bar.b),
                    )
                    .set(
                        "ButtonBackgroundPressed",
                        Color::argb(120, sel_bar.r, sel_bar.g, sel_bar.b),
                    ),
            )
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .horizontal_content_alignment(HorizontalAlignment::Stretch)
            .vertical_alignment(VerticalAlignment::Stretch)
            .min_height(0.0)
            .max_height(h)
            .padding(Thickness::uniform(0.0))
            .background(Brush::Solid(Color::transparent()))
            // v1.2.2 WinUI Button 模板边框厚 1，内容区左内缩 1 DIP：
            // 未选中行列界比表头/选中行（无 Button 包裹）右移 1，
            // 125% 缩放下分隔线肉眼错位。内容左移 1 抵消内缩，
            // 三者列界原点一致（Hardy v1.2.1 实测残留）。
            .content(
                Grid::new()
                    .margin(Thickness::new(-1.0, 0.0, 0.0, 0.0))
                    .children((inner,)),
            )
            .on_click(on_click)
            .into(),
    );
    children.push(
        Border::new()
            .background(Brush::Solid(line))
            .height(1.0)
            .vertical_alignment(VerticalAlignment::Bottom)
            .into(),
    );
    Grid::new()
        .height(h)
        .min_height(h)
        .max_height(h)
        .children(children)
}

struct DraftRow {
    specialty: Specialty,
    var_name: String,
    location: String,
    name: String,
    formula: String,
    count_expr: String,
    unit: String,
    note: String,
    item_code: String,
    item_feature: String,
    custom_code: String,
}

impl Default for DraftRow {
    fn default() -> Self {
        Self {
            specialty: Specialty::Civil,
            var_name: String::new(),
            location: String::new(),
            name: String::new(),
            formula: String::new(),
            count_expr: "1".into(),
            unit: "m³".into(),
            note: String::new(),
            item_code: String::new(),
            item_feature: String::new(),
            custom_code: String::new(),
        }
    }
}

struct GcspApp {
    settings: AppSettings,
    show_settings: bool,
    /// 1.3.0第2批 行详情右栏（264px，可收起为36px条）
    show_detail_rail: bool,
    /// 1.3.0第2批 左树节点操作⋯浮层菜单
    show_tree_menu: bool,
    fx_expanded: bool,
    plaster_include_beam_side: bool,
    cad_search: String,
    show_unmapped_blocks: bool,
    diag_unsupported_open: bool,
    template_help_open: bool,
    show_new_proj_bar: bool,
    /// beta.34 顶栏「新建 ▾」「打开 ▾」菜单展开行
    show_new_menu: bool,
    show_open_menu: bool,
    /// beta.34 公式模板覆盖式抽屉（同设置弹窗，不占右栏布局；
    /// 启动默认关，settings.show_wizard 仅作旧设置兼容同步）
    show_wizard_drawer: bool,
    /// beta.34 步骤失效标记：前面步骤改动后，该步起结果
    /// 标「需重新生成」（None=无失效）
    cad_stale_from: Option<usize>,
    /// beta.34 图幅楼栋/楼层缓存 (key, buildings, floors)：左侧
    /// 图幅列表每帧渲染不重扫全图文字
    scope_meta_cache: std::cell::RefCell<(String, Vec<String>, Vec<String>)>,
    new_proj_name: String,
    new_proj_divs: [bool; 9],
    active_drag_edge: u8,
    tab: WorkspaceTab,

    doc: ProjectDoc,
    /// beta.22 单元格编辑会话 (行, 字段)：同一格连续打字只在开始时
    /// 记一次撤销快照；切行/切格/其他操作后重置
    edit_session: Option<(usize, u8)>,
    /// beta.32 上次编辑快照时刻：同格停顿>1s 再改记新一步，撤销逐步回退
    last_edit_snapshot: Option<Instant>,
    /// beta.22 当前编辑字段序（Tab 下一格用）
    edit_field: u8,
    /// beta.22 工具栏「更多」展开
    show_more_buttons: bool,
    undo_stack: Vec<ProjectDoc>,
    redo_stack: Vec<ProjectDoc>,
    is_dirty: bool,

    cached_evals: Vec<EvalRowOutput>,
    /// beta.6 汇总页缓存：分组汇总在 recalc_cache 时算好排序，view 只读，
    /// 不再每帧 summarize+sort（大工程整树重建时避免重影/卡顿）
    cached_summary_entries: Vec<SummaryEntry>,
    /// 汇总页分页页码（0 起，每页 60 行，只构建当前页 View 减整树节点）
    summary_page: usize,
    selected_row_idx: Option<usize>,
    focus_group_idx: Option<usize>,
    focus_only: bool,
    current_file: Option<PathBuf>,
    pending_unsaved: Option<PendingUnsavedAction>,
    last_autosave_hash: u64,
    last_autosave_at: Option<Instant>,
    draft: DraftRow,
    status_text: String,

    // beta.3 计算书搜索/筛选/检查（检查仅按钮或进入汇总页时运行，不随渲染重算）
    row_search: String,
    row_status_filter: RowStatusFilter,
    check_issues: Vec<Issue>,
    check_ran: bool,

    wizard_spec: Specialty,
    wizard_kind: WizardKind,
    wizard_vals: [String; 5],
    wizard_preview: String,

    active_drawing_idx: Option<usize>,
    cad_doc: Option<CadDocument>,
    cad_mm_to_m: bool,
    cad_highlight_layer: Option<String>,
    /// v1.3.0-beta.1 当前高亮的逐笔墙段（选中逐笔行/来源定位时
    /// 设置；平移/缩放/切图幅不清除，画布持续圈出同一段；
    /// 切到其他图纸时不画、切回恢复，清高亮/换工程时清除）
    cad_highlight_segment: Option<WallSegmentRecord>,
    /// 段卡输入草稿（人工扣减宽/高/m³/说明、逐段高度）与已同步
    /// 的 (行下标, 段ID)：换行才重置草稿，同行重载不 wipe 输入
    seg_manual_w_input: String,
    seg_manual_h_input: String,
    seg_manual_m3_input: String,
    seg_manual_note_input: String,
    /// 人工扣减类型（0构造柱/1门窗/2其他；落盘 manual_deduction_kind）
    seg_manual_type: u8,
    /// 人工扣减来源键草稿（如 GZ1/C1515，防双扣精确判定）
    seg_manual_source_input: String,
    seg_edit_expanded: bool,
    seg_cred_expanded: bool,
    seg_height_input: String,
    /// 段卡改墙厚输入草稿（mm，空=图示厚）
    seg_thickness_input: String,
    seg_edit_key: Option<(usize, String)>,
    /// 1.3.0第3批 点一笔墙：墙网缓存/当前拾取段/墙高墙厚草稿
    pick_wall_cache: Option<PickWallCache>,
    picked_wall: Option<PickedWallSeg>,
    pick_wall_height_input: String,
    pick_wall_thickness_input: String,
    /// 画布定位范围（闭合环/图层/全图），None=主体范围自动缩放
    cad_focus_bounds: Option<(f64, f64, f64, f64)>,
    /// 选中的闭合环 (图层, 环序号)，与画布红色徽章对应
    cad_selected_region: Option<(String, usize)>,
    /// 画布显示宽上限档位（DIP，0=填满）；实际宽高见 eff_canvas_size
    cad_canvas_w: f64,
    cad_zoom: f64,
    cad_pan_x: f64,
    cad_pan_y: f64,
    /// 双缓冲预览帧槽位 [0]/[1]：前台帧显示，后台帧 opacity=0
    /// 预解码，ImageOpened 后才翻帧（旧版单 Image 换源，WinUI
    /// 异步解码期间露底色闪空白，是停稳换帧闪烁主因）。
    cad_frames: [Option<CadFrame>; 2],
    cad_frame_front: usize,
    /// 后缓冲中等待 ImageOpened 的帧序号
    cad_frame_pending_open: Option<u64>,
    /// 前台帧视图快照是否属于当前图纸（切图/导入后失效，
    /// 旧图帧只作占位不做仿射变换，防旧图被新视图拉扯跳变）
    cad_frame_view_valid: bool,
    /// 后台渲染进行中帧的视图快照（完成时写入后缓冲帧）
    cad_render_view: (f64, (f64, f64)),
    cad_render_seq: u64,
    /// 类别筛选（只看墙/只看柱…），None=全部
    cad_category_filter: Option<ComponentCategory>,
    /// 拖拽状态 (起点x, 起点y, 上次x, 上次y, 是否已超过点击阈值)
    cad_drag: Option<(f64, f64, f64, f64, bool)>,
    /// 拖拽渲染节流：上次渲染时刻 + 是否有待补渲染
    cad_last_render: Option<Instant>,
    cad_render_pending: bool,
    /// 画布内最近指针位置 (DIP, 时刻)：滚轮以光标为中心缩放用
    cad_hover: Option<(f64, f64, Instant)>,
    /// 中键拖拽平移状态 (上次x, 上次y)；左键留给拾取（评审 beta.17）
    cad_middle_drag: Option<(f64, f64)>,
    /// beta.26 残余闪烁治理：预览变换不再存 offset/scale/anchor
    /// 增量状态（旧版锚点随光标移动而改、scale 钳制 [0.2,20]
    /// 与相对倍率不符，缩放中光标一动图像就跳）。变换在 view
    /// 中由帧视图快照与当前逻辑视图现算仿射，恒精确对齐。
    cad_zoom_settle_at: Option<Instant>,
    /// tray 中键平移活跃截止时刻（见 CAD_MIDDLE_ACTIVE_MS）
    cad_middle_active_until: Option<Instant>,
    /// 最近一次 WinUI 中键指针移动时刻：tray 中键增量与之去重，
    /// 两路同时报同一拖拽时只走一路（旧版双路叠加平移跳变）
    cad_last_middle_move: Option<Instant>,
    /// 分隔条预览线状态栏文本节流时刻
    cad_last_drag_preview_at: Option<Instant>,
    /// beta.23 后台渲染进行中的序号（None=空闲）；进行中再请求只记
    /// pending，完成后按最新状态补渲一帧（合并，不排队积压）
    cad_render_inflight: Option<u64>,
    /// beta.25 视图版本号：zoom/pan 每次变化 +1；后台渲染记录开始
    /// 时的版本，完成时版本已变=过期帧，丢弃不换帧。旧版渲染在
    /// 拖拽/缩放中途完成时直接换帧并清预览变换，图像跳回旧位置
    /// 再被偏移拉回，是拖拽严重闪烁的主因。
    cad_view_version: u64,
    cad_render_version: u64,
    /// 画布左上角客户区 DIP（指针事件动态记录，滚轮光标换算用）
    cad_canvas_origin: Option<(f64, f64)>,
    /// 上次中键按下时刻：中键双击适应窗口判定
    cad_last_middle_press: Option<Instant>,
    // beta.3 测量工具状态
    cad_tool: CadTool,
    cad_measure_first: Option<(f64, f64)>,
    cad_pending: Option<PendingMeasure>,
    cad_excluded_blocks: HashSet<usize>,
    cad_snap_text: String,
    cad_last_snap_check: Option<Instant>,
    /// 待确认队列/图块计数缓存：仅图纸或排除集变化时重算，渲染/拖拽不重扫图元（防卡死）
    cad_uncertain_cache: Vec<UncertainItem>,
    cad_block_counts_cache: Vec<BlockCount>,
    /// beta.26 未认领墙线标红缓存：几何扫描完成时算一次，
    /// options 每帧只 clone 集合（真图旧版每帧 O(P·W) 重算）
    cad_unclaimed_cache: HashSet<usize>,
    /// 重导差异报告 + 被人工覆盖/锁定保留待确认的新量测
    diff_report: Vec<MeasurementDiff>,
    diff_held: Vec<MeasurementRecord>,
    /// beta.4 表头拖宽状态 (settings 列索引, 起始x, 起始显示宽度)
    col_drag: Option<(usize, f64, f64)>,
    /// beta.31 表头列界悬停 (settings 列索引)：高亮竖线+左右拖拽
    /// 光标；拖拽中以 col_drag 为准，悬停只在未拖拽时更新
    col_hover: Option<usize>,
    /// beta.7 单元格选中 (行下标, 列 pos)：点击可填充列单元格
    /// 设置，右下角填充柄拖拽向下填充；编号/引用/工程量/来源/
    /// 状态无单元格选中（点击只选行）。与 selected_row_idx 同步
    /// （选中格所在行即编辑行），普通选行时清除。
    /// beta.8 全部工程总表视图（true 显示所有计算表行汇总；
    /// false 只显示当前表 doc.active_sheet_id）
    show_all_sheets: bool,
    /// beta.9 左树选中文件夹（None=选中当前表/全部总表）
    selected_folder_id: Option<String>,
    /// beta.9 左树折叠节点 key 集（root/folder:id/sheet:id）
    tree_collapsed: HashSet<String>,
    /// beta.9 原地重命名 (是否文件夹, id, 草稿)，None=未编辑
    tree_rename: Option<(bool, String, String)>,
    /// beta.9 左树双击检测 (节点key, 上次点击时刻)
    tree_last_click: Option<(String, Instant)>,
    /// beta.9 公式检查结果面板已关闭（结果色保留在按钮）
    check_panel_hidden: bool,
    /// beta.9 常量区选中的用户常量（doc.parameters 下标）
    selected_const_idx: Option<usize>,
    cell_sel: Option<(usize, u8)>,
    /// beta.7 Shift+点同列另一格设的第二种子行（两行种子，
    /// core fill_values_for：文本列数字递增、公式/件数/单位
    /// 原样复制）；None=单种子复制。
    cell_seed2: Option<usize>,
    /// beta.7 填充柄拖拽中 (按下窗口 y, 当前预览目标行数)：
    /// 预览只高亮不写入，松手一次写入整批（撤销一步），
    /// Esc/捕获丢失取消。
    fill_drag: Option<(f64, usize)>,
    /// beta.7 计算书当前可见行序缓存（view 渲染时写入）：填充
    /// 目标按可见行序向下取（筛选/只看本分部时不填隐藏行）。
    table_visible_cache: std::cell::RefCell<Vec<usize>>,
    /// beta.31 C5 自动算量结果说明（生成/未生成原因）：结果面板
    /// 显示、✕ 关闭；不再塞进状态栏长文案
    auto_result: Option<String>,
    /// beta.33 生成前预览（文本, 是否计算全部图幅）；确认后才写入
    auto_preview: Option<(String, bool)>,
    /// beta.33 待处理已忽略的类型键集合（整组忽略，不计页签数）
    pending_ignored_groups: HashSet<String>,
    /// beta.33 A4 门窗高度分组填写（键「门900」→高m），预览里填
    dw_height_overrides: HashMap<String, f64>,
    dw_height_inputs: HashMap<String, String>,
    /// beta.35 A8 构造柱截面填写（键「GZ1|w/d/tooth/h」）
    tie_overrides: HashMap<String, f64>,
    tie_inputs: HashMap<String, String>,
    /// beta.35 框选忽略区（当前图纸，原始坐标，随图纸落盘）
    ignore_zones: Vec<(f64, f64, f64, f64)>,
    /// beta.4 小屏：左侧栏折叠（窄窗口默认折叠，可手动展开）
    sidebar_collapsed: bool,
    /// 工程参数表编辑区展开状态（计算书页）
    show_params: bool,
    /// 参数值输入草稿（与 doc.parameters 同序；打字中间态如 "3." 不回写覆盖）
    param_value_drafts: Vec<String>,
    /// 平法钢筋识别结果（扫描当前图纸 text_items 得到）+ 每条勾选状态；
    /// rebar_scanned_for 记录扫描时图纸 id，切换图纸后旧结果不展示/不生成
    rebar_annotations: Vec<RebarAnnotation>,
    rebar_checked: Vec<bool>,
    rebar_scanned_for: Option<String>,
    /// 平法列表定位选中的标注下标（画布红色标记）
    rebar_selected: Option<usize>,
    /// beta.9 几何识别候选（墙/柱/门/窗）+ 勾选状态；geo_scanned_for
    /// 记录扫描时图纸 id，切换图纸后旧结果不展示/不生成（同平法策略）
    geo_candidates: Vec<GeoCandidate>,
    geo_checked: Vec<bool>,
    /// 几何勾选反馈统计（settings 目录 geo_feedback.json）+ 本轮扫描每个
    /// 候选已记录的决定（防同一候选反复勾选重复计数），扫描时重置后者
    geo_feedback: GeoFeedbackStats,
    geo_feedback_marks: Vec<Option<bool>>,
    geo_scanned_for: Option<String>,
    /// 几何列表定位选中的候选下标（画布红色标记，与平法互清）
    geo_selected: Option<usize>,
    /// beta.16 图层/图块指认清单（预选+用户修正，确认后存 doc.layer_assignments）
    layer_assignments: Vec<LayerAssignment>,
    show_layer_assign: bool,
    /// beta.8 计算书表格当前页（窗口化，只构建本页行）
    table_page: usize,
    /// beta.9 拖拽预览线目标值 (分隔条模式, 左宽, 右宽, 目录占比, 详情高)：
    /// 预览模式拖动中只存目标值供状态栏/分隔条高亮，settings 布局冻结，
    /// 松手才应用；None=未在预览拖拽
    drag_preview: Option<(u8, f64, f64, f64, f64)>,
    /// 窗口客户区尺寸 DIP（拖拽轮询采样带回，0=尚未取得）：
    /// 窄屏派生布局的唯一窗口尺寸来源，不落盘、不改 settings
    client_size_dip: (f64, f64),
    /// 画布悬停闭合环 (图层, 环序号, 全局编号#N)：指针移动节流计算，
    /// 仅变化时更新并重绘；经 CadRenderOptions.hover_region 传 cad 层，
    /// 与 selected 独立，不覆盖用户选中
    cad_hover_region: Option<(String, usize, usize)>,
    cad_last_hover_check: Option<Instant>,
    /// beta.28 悬停的几何/平法标记 (rebar_markers 通道下标, 世界
    /// 坐标)：指针移动节流拾取，坐标用于校验下标未因重扫/切图
    /// 失效；经 CadRenderOptions.rebar_hover 传 cad 层画琥珀徽章
    cad_hover_marker: Option<(usize, f64, f64)>,
    /// beta.28 编号徽章开关（默认关：几何/平法只画选中/悬停徽章+
    /// 抽稀小点、闭合环只画选中/悬停；开：全部徽章/闭合环 Auto）
    show_all_marker_badges: bool,
    /// 扫描 PDF 手动入口横幅 (文件名, cad 层错误文案)，关闭或创建
    /// 手动量测图纸后清除；无底图不 OCR、不声称识别了文字
    scan_pdf_notice: Option<(String, String)>,
    /// 两点校准状态：开启后画布点两点得图纸单位距离，再填实际米数
    calib_active: bool,
    calib_first: Option<(f64, f64)>,
    calib_raw_dist: Option<f64>,
    calib_meters_input: String,
    manual_scale_input: String,
    /// 描面积已点顶点（图纸世界坐标），完成/清空后置空
    cad_poly_pts: Vec<(f64, f64)>,
    /// beta.17 分幅清单（图框自动分幅/聚类/框选）+ 当前选定分幅；
    /// 选定后几何识别与自动算量只算该范围，楼层/层高按分幅指定。
    /// 这是当前图纸的分幅工作副本：变更即同步回 doc 对应图纸的
    /// sheet_scopes/active_sheet_scope 随 .gcsp 保存，切图纸/重开恢复
    sheet_scopes: Vec<SheetScope>,
    active_scope: Option<usize>,
    scope_floor_input: String,
    scope_height_input: String,
    /// beta.29 当前分幅层数输入草稿（标准层层数，可手改）
    scope_floor_count_input: String,
    /// beta.29 A1 已确认的整图层高（m）：整图算量用的工程参数/
    /// 默认层高须经用户确认（点确认按钮或手改参数「层高」），
    /// 值变化后与此不符即视为未确认，不静默按 3.0 生成
    whole_storey_confirmed_m: Option<f64>,
    /// beta.27 层高表预填提示（预填了哪幅/冲突候选/未匹配），
    /// 图纸页分幅栏下常显，不随状态栏文案被覆盖而丢失
    storey_prefill_note: String,
    /// beta.27 自动预填的分幅层高（分幅下标→预填值）：用户改楼层时
    /// 若层高仍等于预填值可随新楼层重算，用户手改层高后移除记录
    /// 不再覆盖；分幅清单重建/切图纸时清空（恢复的层高按手填对待）
    storey_prefilled_heights: HashMap<usize, f64>,
    /// 分幅框选拖拽起点（世界坐标）
    scope_drag_start: Option<(f64, f64)>,
    /// beta.17 复核着色开关（默认开：类别着色+未认领墙线标红）
    review_coloring: bool,
    /// 评审顺序4：图纸页右栏当前页签
    cad_side_tab: CadSideTab,
    /// 导入诊断横幅展开（默认收起为「⚠ N项」，点 chip 展开）
    diag_expanded: bool,
    /// 着色/分幅/操作说明展开（默认收起，省画布高度）
    cad_help_expanded: bool,
    /// beta.30 B2 映射模板覆盖弹窗
    show_mapping: bool,
    /// beta.30 B2 已展开闭合环的图层 (图纸id, 图层名)，默认全收起
    expanded_region_layers: HashSet<(String, String)>,
    /// beta.30 B7 用户点选的步骤（None=按状态推断当前步）
    cad_step_override: Option<usize>,
    /// beta.30 B5 分幅类别缓存（与 sheet_scopes 同序，长度不一致时
    /// 在 update 尾部重算，避免 view 每帧 classify 扫全图）
    sheet_kinds_cache: Vec<SheetKind>,
    /// beta.30 B8 分组展开集与每组已显示成员数
    geo_expanded_groups: HashSet<String>,
    geo_group_visible: HashMap<String, usize>,
    rebar_expanded_groups: HashSet<String>,
    rebar_group_visible: HashMap<String, usize>,
}

impl GcspApp {
    /// v1.2.0: 自动保存草稿路径（temp/squirrel_qty/autosave_draft.gcsp）
    fn autosave_draft_path() -> PathBuf {
        std::env::temp_dir()
            .join("squirrel_qty")
            .join("autosave_draft.gcsp")
    }

    /// v1.2.0: 修改后把工程写到草稿文件（内容没变则跳过，避免拖拽轮询反复写盘）
    fn write_autosave_draft(&mut self) {
        if !self.is_dirty {
            return;
        }
        // 节流：距上次自动保存不足 2 秒直接跳过，避免高频消息反复序列化整个工程（含图纸 payload）
        if let Some(t) = self.last_autosave_at {
            if t.elapsed() < Duration::from_secs(2) {
                return;
            }
        }
        self.last_autosave_at = Some(Instant::now());
        self.persist_active_cad_into_doc();
        let Ok(json) = serde_json::to_string(&self.doc) else {
            return;
        };
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        json.hash(&mut hasher);
        let h = hasher.finish();
        if h == self.last_autosave_hash {
            return;
        }
        let path = Self::autosave_draft_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&path, &json).is_ok() {
            self.last_autosave_hash = h;
        }
    }

    fn clear_autosave_draft(&mut self) {
        self.last_autosave_hash = 0;
        let _ = std::fs::remove_file(Self::autosave_draft_path());
    }

    fn schedule_drag_poll(
        context: &ComponentContext<Self>,
        fast: bool,
        preview: bool,
        known_client: (f64, f64),
    ) {
        Self::schedule_drag_poll_settle(context, fast, preview, known_client, None, false)
    }

    fn schedule_drag_poll_settle(
        context: &ComponentContext<Self>,
        fast: bool,
        preview: bool,
        known_client: (f64, f64),
        settle_in: Option<Duration>,
        canvas_active: bool,
    ) {
        // beta.8 拖拽节流实时跟随（修 beta.7 吞消息松手跳变/迟滞）：
        // 后台 8ms 采样，布局值变化 >=1.5px（百分比 >=0.4）且距上次
        // 发送 >=16ms（约 60fps 上限）才向 UI 发一条纯布局消息；
        // update 中该消息只改 settings 布局字段，不 recalc/不汇总/
        // 不重绘画布/不落盘，松手 finished 才落盘+同步快照。
        // 表格窗口化（每页 80 行）后整树重建成本已大幅下降。
        // beta.9 预览线模式（preview=true）拖动中布局冻结，只需更新
        // 状态栏目标值/分隔条高亮，采样降到 33ms（约 30fps）进一步
        // 减少整树重建；松手 finished 最多延迟一帧采样即应用。
        context.spawn_background(move |_| {
            let mut fast = fast;
            let mut prev_active: Option<u8> = None;
            // 窗口尺寸变化也要唤醒 UI 重排（窄屏派生布局）：与 app 已知
            // 尺寸差 >=8 DIP 才发消息，避免每轮轮询都整树重建
            let mut prev_client: Option<(f64, f64)> = if known_client.0 > 0.0 {
                Some(known_client)
            } else {
                None
            };
            let mut last_sent: Option<(f64, f64, f64, f64)> = None;
            let mut last_at = Instant::now() - Duration::from_millis(100);
            let mut last_fill_y = f64::MIN;
            let poll_start = Instant::now();
            loop {
                // beta.21 跟手：画布激活时8ms采样（旧60ms是滚轮/中键
                // 不跟手主因）；事件在tray原子队列累积合并，不积压
                // beta.23 事件合并每帧最多一次：画布激活时 16ms 采样
                // （约60fps），滚轮/中键增量在 tray 原子队列累积，
                // 一帧只向 UI 发一条消息，整树重建不超帧率。
                std::thread::sleep(Duration::from_millis(if fast || canvas_active {
                    if preview && !canvas_active { 33 } else { 16 }
                } else {
                    60
                }));
                // 后台渲染完成：唤醒 UI 双缓冲换帧（beta.6 窗口
                // 拖动中不回 UI，拖完下一轮采样再换帧）
                if !tray::window_moving()
                    && CAD_RENDER_RESULT
                        .lock()
                        .map(|g| g.is_some())
                        .unwrap_or(false)
                {
                    return AppMsg::DragPollTick(tray::sample_edge_drag());
                }
                // 滚轮停稳到期：唤醒UI做全量渲染（无新事件也要返回一帧）
                if let Some(d) = settle_in {
                    if poll_start.elapsed() >= d && !tray::wheel_pending() && !tray::window_moving()
                    {
                        let mut tick = tray::sample_edge_drag();
                        tick.settle_due = true;
                        return AppMsg::DragPollTick(tick);
                    }
                }
                let tick = tray::sample_edge_drag();
                // beta.10 填充拖拽轮询驱动：左键松开必回 UI 提交，
                // 按下中光标Y变化回 UI 更新预览（不依赖指针捕获）
                if let Some((fy, lbtn)) = tick.fill_cursor {
                    let fy_changed = (fy - last_fill_y).abs() >= 2.0;
                    last_fill_y = fy;
                    if !lbtn || fy_changed {
                        return AppMsg::DragPollTick(tick);
                    }
                }
                // beta.6 窗口拖动中：不回 UI（不整树重建），
                // 继续后台采样等拖完；prev_client/prev_active
                // 不更新，拖完首帧尺寸变化一次性同步重排
                if tick.window_moving {
                    continue;
                }
                let finished = matches!(tick.changed, Some((.., true)));
                let dragging = matches!(tick.changed, Some((.., false)));
                let hover_changed =
                    !dragging && prev_active.map(|p| p != tick.active_mode).unwrap_or(false);
                let layout_due = match tick.changed {
                    Some((lw, rw, pct, dh, false)) => {
                        let moved = last_sent
                            .map(|(a, b, c, d)| {
                                (lw - a).abs() >= 1.5
                                    || (rw - b).abs() >= 1.5
                                    || (pct - c).abs() >= 0.4
                                    || (dh - d).abs() >= 1.5
                            })
                            .unwrap_or(true);
                        moved && last_at.elapsed() >= Duration::from_millis(16)
                    }
                    _ => false,
                };
                let size_changed = tick.client_w_dip > 0.0
                    && prev_client
                        .map(|(pw, ph)| {
                            (tick.client_w_dip - pw).abs() >= 8.0
                                || (tick.client_h_dip - ph).abs() >= 8.0
                        })
                        .unwrap_or(true);
                if tick.client_w_dip > 0.0 {
                    prev_client = Some((tick.client_w_dip, tick.client_h_dip));
                }
                if finished
                    || layout_due
                    || tick.wheel.is_some()
                    || tick.middle_pan.is_some()
                    || tick.key.is_some()
                    || hover_changed
                    || size_changed
                {
                    return AppMsg::DragPollTick(tick);
                }
                if dragging && last_sent.is_none() {
                    if let Some((lw, rw, pct, dh, _)) = tick.changed {
                        last_sent = Some((lw, rw, pct, dh));
                    }
                }
                prev_active = Some(tick.active_mode);
                fast = dragging;
            }
        });
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(self.doc.clone());
        if self.undo_stack.len() > 100 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
        self.is_dirty = true;
        // beta.5 文档已改：旧公式检查结果作废，按钮回未检查
        // 普通底，不拿过期错误/警告/✓ 着色
        self.check_ran = false;
        self.edit_session = None;
    }

    /// beta.9 左树双击检测（Button 无 DoubleTapped 事件）：
    /// 同一节点 450ms 内第二次点击判双击（同画布中键先例）。
    fn tree_double_click(&mut self, key: &str) -> bool {
        let now = Instant::now();
        let double = self
            .tree_last_click
            .as_ref()
            .is_some_and(|(k, t)| k == key && now.duration_since(*t) < Duration::from_millis(450));
        self.tree_last_click = if double {
            None
        } else {
            Some((key.to_string(), now))
        };
        double
    }

    /// beta.9 提交左树原地重命名（有则提交）：空名/未改名
    /// 直接退出不记撤销；改名成功记一步撤销。选其他节点/
    /// 新建/删除等操作前先调用，避免编辑框残留。
    fn commit_tree_rename_if_any(&mut self) {
        let Some((is_folder, id, draft)) = self.tree_rename.take() else {
            return;
        };
        let new_name = draft.trim().to_string();
        let old_name = if is_folder {
            self.doc.folder_name(&id).to_string()
        } else {
            self.doc.sheet_name(&id).to_string()
        };
        if new_name.is_empty() || new_name == old_name {
            return;
        }
        self.push_undo();
        let ok = if is_folder {
            self.doc.rename_folder(&id, &new_name)
        } else {
            self.doc.rename_sheet(&id, &new_name)
        };
        if ok {
            self.status_text = format!(
                "{}已重命名：{new_name}",
                if is_folder { "文件夹" } else { "计算表" }
            );
        }
    }

    /// beta.22 单元格开始编辑时记一次撤销快照：同一 (行,字段) 连续
    /// 打字不重复记；撤销回到编辑前，重做栈在新编辑时清空，
    /// 不会覆盖新录内容。字段:0名称1公式2件数3代码4备注5编码
    /// 6特征7单位8编号9部位。beta.7 在可填充字段打字即把填充
    /// 单元格选中同步到该格（选中行内点编辑框无消息，靠打字/
    /// 下拉选择定位填充柄所在列）。
    fn begin_cell_edit(&mut self, field: u8) {
        self.edit_field = field;
        let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) else {
            return;
        };
        let cell_pos = match field {
            // beta.9 部位 field9→pos2、名称 field0→pos1
            9 => Some(2u8),
            0 => Some(1),
            1 => Some(3),
            2 => Some(4),
            7 => Some(5),
            4 => Some(10),
            _ => None,
        };
        if let Some(pos) = cell_pos {
            if self.doc.rows[idx].kind == RowKind::Item && self.cell_sel != Some((idx, pos)) {
                self.cell_sel = Some((idx, pos));
                self.cell_seed2 = None;
            }
        }
        if self.doc.rows[idx].locked {
            return;
        }
        let paused = self
            .last_edit_snapshot
            .is_some_and(|t| t.elapsed() > Duration::from_millis(1000));
        if self.edit_session != Some((idx, field)) || paused {
            self.undo_stack.push(self.doc.clone());
            if self.undo_stack.len() > 100 {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
            self.edit_session = Some((idx, field));
            self.last_edit_snapshot = Some(Instant::now());
        }
    }

    fn recalc_cache(&mut self) {
        // beta.8 新行 sheet_id 空归当前表、旧文件归默认表
        self.doc.ensure_sheets();
        self.cached_evals = evaluate_tree(&self.doc);
        // beta.31 C5 状态栏精简后不再算全工程汇总串（原 cached_summary
        // 每帧塞状态栏）；分部小计/错误/待核对由 status_bar_text 现算，
        // 全量汇总在汇总页。
        // beta.6：分组汇总缓存（楼层→专业→清单项排序），汇总页 view 直接读，
        // 数据变化时随 recalc_cache 一并刷新，避免每帧重算导致过渡重影。
        let mut entries = summarize(&self.doc, SummaryDimension::FloorListItem);
        let spec_rank = |e: &SummaryEntry| match e
            .row_indices
            .first()
            .and_then(|&i| self.doc.rows.get(i))
            .map(|r| r.specialty)
        {
            Some(Specialty::Civil) => 0u8,
            Some(Specialty::Mep) => 1,
            Some(Specialty::Decoration) => 2,
            Some(Specialty::Rebar) => 3,
            None => 4,
        };
        entries.sort_by(|a, b| {
            (a.floor == gcsp_core::UNASSIGNED_FLOOR)
                .cmp(&(b.floor == gcsp_core::UNASSIGNED_FLOOR))
                .then(a.floor.cmp(&b.floor))
                .then(spec_rank(a).cmp(&spec_rank(b)))
                .then(a.item_name.cmp(&b.item_name))
                .then(a.unit.cmp(&b.unit))
        });
        self.cached_summary_entries = entries;
    }

    fn persist_active_cad_into_doc(&mut self) {
        if let (Some(idx), Some(cad)) = (self.active_drawing_idx, &self.cad_doc) {
            // unit_mm_to_m 为旧字段兼容：以 cad.scale 是否为 mm 为准
            let mm = (cad.scale - 0.001).abs() < 1e-12;
            if let Some(slot) = self.doc.drawings.get_mut(idx) {
                slot.unit_mm_to_m = mm;
                if let Ok(json) = cad.to_json() {
                    slot.payload_json = json;
                }
            }
        }
        // 分幅随所属图纸一并落盘（保存/另存/自动草稿都经此路径）
        self.sync_sheet_scopes_into_doc();
    }

    /// beta.17 分幅持久化：把当前图纸的分幅工作副本写回 doc 中
    /// 对应图纸，随保存 .gcsp 落盘。分幅变更（自动分幅/框选/
    /// 选幅/改楼层层高）后立即调用，切图纸时旧图纸分幅不丢失。
    fn sync_sheet_scopes_into_doc(&mut self) {
        if let Some(slot) = self
            .active_drawing_idx
            .and_then(|idx| self.doc.drawings.get_mut(idx))
        {
            slot.sheet_scopes = self
                .sheet_scopes
                .iter()
                .map(|sc| SheetScopeRecord {
                    name: sc.name.clone(),
                    bounds: sc.bounds,
                    floor: sc.floor.clone(),
                    storey_height_m: sc.storey_height_m,
                    // beta.29 层数随分幅落盘（core SheetScopeRecord
                    // .floor_count 与 cad SheetScope 对应）
                    floor_count: sc.floor_count,
                    source: sc.source.label().to_string(),
                })
                .collect();
            slot.active_sheet_scope = self.active_scope.filter(|&i| i < self.sheet_scopes.len());
            slot.ignore_zones = self
                .ignore_zones
                .iter()
                .map(|z| [z.0, z.1, z.2, z.3])
                .collect();
        }
    }

    /// 从 doc 中当前图纸恢复分幅工作副本（切图纸/打开工程/撤销重做
    /// 后调用）：只取该图纸自己的分幅，不串幅；选定下标越界时
    /// 回退整图。无当前图纸时清空。
    fn restore_sheet_scopes_from_doc(&mut self) {
        let saved = self
            .active_drawing_idx
            .and_then(|idx| self.doc.drawings.get(idx));
        match saved {
            Some(saved) => {
                self.sheet_scopes = saved
                    .sheet_scopes
                    .iter()
                    .map(|r| SheetScope {
                        name: r.name.clone(),
                        bounds: r.bounds,
                        floor: r.floor.clone(),
                        storey_height_m: r.storey_height_m,
                        floor_count: r.floor_count,
                        source: SheetScopeSource::from_label(&r.source),
                    })
                    .collect();
                self.active_scope = saved
                    .active_sheet_scope
                    .filter(|&i| i < self.sheet_scopes.len());
                self.ignore_zones = saved
                    .ignore_zones
                    .iter()
                    .map(|z| (z[0], z[1], z[2], z[3]))
                    .collect();
            }
            None => {
                self.sheet_scopes.clear();
                self.active_scope = None;
                self.ignore_zones.clear();
            }
        }
        // 楼层/层高输入框跟随选定分幅
        match self.active_scope.and_then(|i| self.sheet_scopes.get(i)) {
            Some(sc) => {
                self.scope_floor_input = sc.floor.clone();
                self.scope_height_input = sc
                    .storey_height_m
                    .map(|v| format!("{v}"))
                    .unwrap_or_default();
                self.scope_floor_count_input =
                    sc.floor_count.map(|v| format!("{v}")).unwrap_or_default();
            }
            None => {
                self.scope_floor_input.clear();
                self.scope_height_input.clear();
                self.scope_floor_count_input.clear();
            }
        }
        self.scope_drag_start = None;
        // 恢复的分幅层高按手填对待，旧图纸的预填记录/提示不串幅
        self.storey_prefilled_heights.clear();
        self.storey_prefill_note.clear();
    }

    /// 图纸文件名中的楼层提及（beta.29 A1 后备）：幅内图名推不出
    /// 楼层时用，如文件名「六至十二层平面图.dwg」。来源依次取
    /// 工程图纸名、cad display_name；只认明示楼层（层/F 锚点，
    /// 见 floor_mention_in_text），裸数字不猜。返回 (楼层, 文件名)。
    fn drawing_filename_floor(&self) -> Option<(ScopeFloor, String)> {
        let mut names: Vec<String> = Vec::new();
        if let Some(d) = self
            .active_drawing_idx
            .and_then(|i| self.doc.drawings.get(i))
        {
            names.push(d.name.clone());
        }
        if let Some(cad) = &self.cad_doc {
            names.push(cad.display_name.clone());
        }
        for name in names {
            let name = name.trim().to_string();
            if name.is_empty() {
                continue;
            }
            if let Some(f) = floor_mention_in_text(&name) {
                return Some((f, name));
            }
        }
        None
    }

    /// 整图（不分幅）算量层高：工程参数「层高」有效值优先，
    /// 缺失时默认 3.0。返回 (层高m, 是否来自工程参数)。
    /// 默认值/参数值都须经用户确认才可生成（见
    /// whole_storey_confirmed_m），不得静默按 3.0 算量。
    fn whole_storey_height(&self) -> (f64, bool) {
        match self
            .doc
            .parameter_value("层高")
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            Some(v) => (v, true),
            None => (3.0, false),
        }
    }

    /// 整图层高是否已经用户确认且确认值与现值一致。
    fn whole_storey_confirmed(&self) -> bool {
        let (h, _) = self.whole_storey_height();
        self.whole_storey_confirmed_m
            .is_some_and(|c| (c - h).abs() < 0.001)
    }

    /// beta.27 层高预填：整图提取层高表（层高表常在说明/剖面幅，
    /// 不裁平面幅），按分幅楼层（用户填的或幅内图名推断）预填
    /// 分幅层高。单候选直接预填；多候选（多栋层高不同/多表冲突）
    /// 不擅自取首个，提示按本栋在层高框填；用户手填的层高不覆盖，
    /// 自动预填值在楼层变更后可重算。`only` 限定单幅（选幅/改
    /// 楼层/算量前），None 为全部平面/未知幅（导入/自动分幅时）。
    /// `fill_floor_from_title` 时图名推断的楼层一并填入分幅楼层。
    /// beta.29：幅内推不出楼层时从图纸文件名取楼层预填并提示
    /// 核对（多幅平面时不自动归属）；层数由 X至Y层推断预填
    /// （手改不覆盖）；无层高表时仍做楼层/层数预填。
    /// 返回提示文案并存入 `storey_prefill_note` 常显。
    fn prefill_storey_heights(
        &mut self,
        only: Option<usize>,
        fill_floor_from_title: bool,
    ) -> String {
        let Some(cad) = self.cad_doc.clone() else {
            return String::new();
        };
        // 整图提取：cad 按阅读顺序挑层高相关文字，core 解析层高表。
        // 无层高表时不早退：文件名楼层后备/层数推断仍要预填，
        // 层高缺失留待生成入口拦截提示手填（beta.29 A1）。
        let entries_all = parse_storey_height_table(&storey_height_texts(&cad));
        // beta.33 A2 多栋层高表按楼栋分组：图纸名含楼栋号（如
        // 1-1#）时只取该栋+无楼栋条目，13-18层 3.7/5.5 不再混
        let entries: Vec<StoreyHeightEntry> = match building_tag_in_text(&cad.display_name) {
            Some(tag) if entries_all.iter().any(|e| e.building == tag) => entries_all
                .into_iter()
                .filter(|e| e.building.is_empty() || e.building == tag)
                .collect(),
            _ => entries_all,
        };
        // 文件名楼层后备（beta.29 A1）：幅内图名推不出时用
        let filename_floor = self.drawing_filename_floor();
        let mut notes: Vec<String> = Vec::new();
        if self.sheet_scopes.is_empty() {
            // 整图一幅无分幅可预填：楼层取图纸楼层字段，推不出时
            // 取图纸文件名（如「六至十二层平面图」）并提示核对；
            // 单候选且工程参数「层高」缺失时补参数；参数已有值时
            // 不自动改（改参数会影响已有公式联动），只提示核对
            let drawing_floor = self
                .active_drawing_idx
                .and_then(|i| self.doc.drawings.get(i))
                .map(|d| d.floor.trim().to_string())
                .unwrap_or_default();
            let mut floor = floor_mention_in_text(&drawing_floor)
                .or_else(|| parse_floor_label(&drawing_floor).map(ScopeFloor::Single));
            if floor.is_none() {
                if let Some((f, fname)) = &filename_floor {
                    floor = Some(*f);
                    notes.push(format!(
                        "图纸文件名「{fname}」检出楼层{}（{}层），已按此匹配层高，请核对",
                        f.label(),
                        f.floor_count()
                    ));
                }
            }
            // beta.32：多幅平面文件名楼层无法归属（不填楼层/层数防
            // 倍乘），但文件名楼层对应的层高候选唯一时预填层高，
            // 否则平面图幅1层高缺失、自动算量无法汇总（用户实测）。
            let height_floor = floor.or_else(|| filename_floor.as_ref().map(|(f, _)| *f));
            let cands = storey_candidates(&entries, height_floor);
            let floor_txt = floor.map(|f| f.label()).unwrap_or_else(|| "通用".into());
            match cands.as_slice() {
                [h] => match self.doc.parameter_value("层高") {
                    None => {
                        let param = ProjectParameter::new("层高", *h, "m")
                            .with_group("建筑")
                            .with_note("由图纸层高表预填，请按本栋核对");
                        if self.doc.upsert_parameter(param).is_ok() {
                            self.is_dirty = true;
                            notes.push(format!(
                                "整图层高表检出{floor_txt}层高{h}m，已预填工程参数「层高」（算量前请确认）"
                            ));
                        }
                    }
                    Some(cur) if (cur - h).abs() >= 0.001 => notes.push(format!(
                        "整图层高表检出{floor_txt}层高{h}m，与工程参数「层高」现值{cur}m不同，未自动改参数（避免影响已有公式），请核对后改参数或分幅填层高"
                    )),
                    _ => {}
                },
                [] => {
                    if entries.is_empty() && !self.whole_storey_confirmed() {
                        let (h, from_param) = self.whole_storey_height();
                        notes.push(if from_param {
                            format!(
                                "未检出层高表：整图层高按工程参数「层高」{h}m，算量前请在分幅栏确认"
                            )
                        } else {
                            "未检出层高表：整图层高请填工程参数「层高」并在分幅栏确认后算量"
                                .into()
                        });
                    } else if floor.is_some() {
                        notes.push(format!(
                            "整图层高表（{}条）中无{floor_txt}对应层高，请填工程参数「层高」并确认",
                            entries.len()
                        ));
                    }
                }
                many => notes.push(format!(
                    "整图层高表{floor_txt}有多个候选层高{}m（多栋/多表冲突），未自动预填，请按本栋填工程参数「层高」或分幅层高",
                    many.iter().map(|h| format!("{h}")).collect::<Vec<_>>().join("/")
                )),
            }
            let note = notes.join("；");
            self.storey_prefill_note = note.clone();
            return note;
        }
        // 文件名楼层只在全图仅一幅非排除幅时自动归属该幅；多幅
        // 平面并排时文件名楼层无法确定是哪一幅，不逐幅乱填，
        // 只提示逐幅核对（防标准层层数被多幅重复倍乘）
        let plan_like_count = self
            .sheet_scopes
            .iter()
            .filter(|sc| classify_sheet_kind(&cad, sc).0 != SheetKind::Excluded)
            .count();
        let mut filename_withheld = false;
        let indices: Vec<usize> = match only {
            Some(i) if i < self.sheet_scopes.len() => vec![i],
            Some(_) => Vec::new(),
            None => (0..self.sheet_scopes.len()).collect(),
        };
        for i in indices {
            let scope = self.sheet_scopes[i].clone();
            if classify_sheet_kind(&cad, &scope).0 == SheetKind::Excluded {
                continue;
            }
            // 楼层：用户填的/幅内图名优先，推不出时文件名后备
            let inferred = infer_scope_floor(&cad, &scope);
            let mut floor = inferred.map(|(f, _)| f);
            let mut from_filename: Option<String> = None;
            if floor.is_none() {
                if let Some((f, fname)) = &filename_floor {
                    if plan_like_count <= 1 {
                        floor = Some(*f);
                        from_filename = Some(fname.clone());
                    } else {
                        filename_withheld = true;
                    }
                }
            }
            let floor_txt = floor.map(|f| f.label()).unwrap_or_else(|| "通用".into());
            // 楼层/层数预填（层高已手填的幅同样补楼层/层数）：
            // 图名推断仅在 fill_floor_from_title 时填楼层框，
            // 文件名后备直接预填并明示请核对；层数由 X至Y层
            // 推断（单层 1），用户手改过的层数不覆盖
            {
                let sc = &mut self.sheet_scopes[i];
                if sc.floor.trim().is_empty()
                    && (from_filename.is_some()
                        || (fill_floor_from_title
                            && inferred.is_some_and(|(_, from_title)| from_title)))
                {
                    sc.floor = floor_txt.clone();
                }
                if sc.floor_count.is_none_or(|c| c == 0) {
                    if let Some(f) = floor {
                        sc.floor_count = Some(f.floor_count());
                    }
                }
            }
            if let Some(fname) = &from_filename {
                notes.push(format!(
                    "「{}」幅内未推得楼层，已按图纸文件名「{fname}」预填楼层{floor_txt}（{}层），请核对",
                    scope.name,
                    floor.map(|f| f.floor_count()).unwrap_or(1)
                ));
            } else if let Some(f) = floor {
                if f.floor_count() > 1 && scope.floor_count.is_none_or(|c| c == 0) {
                    notes.push(format!(
                        "「{}」按{floor_txt}推断层数{}层（分幅栏「层数」可改）",
                        scope.name,
                        f.floor_count()
                    ));
                }
            }
            let recorded = self.storey_prefilled_heights.get(&i).copied();
            let refillable = scope.storey_height_m.is_none()
                || recorded
                    .is_some_and(|r| scope.storey_height_m.is_some_and(|h| (h - r).abs() < 0.001));
            if !refillable {
                continue;
            }
            // beta.32 多幅文件名楼层不归属楼层/层数，但层高候选
            // 唯一时预填层高（平面图幅1 5.5m），自动算量可汇总
            let height_floor = floor.or_else(|| filename_floor.as_ref().map(|(f, _)| *f));
            let cands = storey_candidates(&entries, height_floor);
            match cands.as_slice() {
                [h] => {
                    let h = *h;
                    let sc = &mut self.sheet_scopes[i];
                    let changed = sc
                        .storey_height_m
                        .is_none_or(|cur| (cur - h).abs() >= 0.001);
                    sc.storey_height_m = Some(h);
                    self.storey_prefilled_heights.insert(i, h);
                    if changed || only.is_some() {
                        notes.push(format!(
                            "「{}」{}层高预填{h}m{}（整图层高表，可改）",
                            scope.name,
                            if floor.is_none() {
                                format!(
                                    "按文件名楼层{}",
                                    height_floor.map(|f| f.label()).unwrap_or_default()
                                )
                            } else {
                                floor_txt.clone()
                            },
                            if storey_height_is_derived(&entries, floor, h) {
                                "（由楼面标高差推导）"
                            } else {
                                ""
                            }
                        ));
                    }
                }
                [] => {
                    // 旧预填值与新楼层不匹配时清掉，不留过期层高
                    if recorded.is_some() {
                        self.sheet_scopes[i].storey_height_m = None;
                        self.storey_prefilled_heights.remove(&i);
                    }
                    if entries.is_empty() {
                        notes.push(format!(
                            "「{}」未检出层高表且层高未填，请在分幅栏「层高m」框手填该幅层高",
                            scope.name
                        ));
                    } else if floor.is_some() {
                        notes.push(format!(
                            "「{}」{floor_txt}在整图层高表（{}条）中无对应层高，请手填层高",
                            scope.name,
                            entries.len()
                        ));
                    } else {
                        notes.push(format!(
                            "「{}」楼层未明且层高表无通用层高，请填楼层或在分幅栏手填层高",
                            scope.name
                        ));
                    }
                }
                many => {
                    if recorded.is_some() {
                        self.sheet_scopes[i].storey_height_m = None;
                        self.storey_prefilled_heights.remove(&i);
                    }
                    notes.push(format!(
                        "「{}」{floor_txt}层高有多个候选{}m（多栋层高不同/多表冲突），未自动预填，请按本栋在分幅层高框填",
                        scope.name,
                        many.iter().map(|h| format!("{h}")).collect::<Vec<_>>().join("/")
                    ));
                }
            }
        }
        if filename_withheld {
            if let Some((f, fname)) = &filename_floor {
                notes.push(format!(
                    "图纸文件名「{fname}」含楼层{}，但本图多幅平面无法确定归属，未自动预填楼层，请逐幅核对填写楼层/层数",
                    f.label()
                ));
            }
        }
        let note = if notes.is_empty() {
            String::new()
        } else if entries.is_empty() {
            notes.join("；")
        } else {
            format!(
                "层高表（整图检出{}条）：{}",
                entries.len(),
                notes.join("；")
            )
        };
        // 单幅重算无新提示时保留导入时的全幅提示，不被清空
        if only.is_none() || !note.is_empty() {
            self.storey_prefill_note = note.clone();
        }
        // 楼层/层数/层高预填随分幅落盘（不只选定幅时）
        self.sync_sheet_scopes_into_doc();
        note
    }

    /// 导入后自动分幅并只选平面图幅：封面/说明/图例幅默认排除，
    /// 识别/算量默认只跑选定平面图幅（用户可手动改选整图/其他幅）
    fn auto_select_plan_scope(&mut self) {
        let Some(cad) = self.cad_doc.clone() else {
            return;
        };
        if self.sheet_scopes.is_empty() {
            self.sheet_scopes = detect_sheet_frames(&cad);
        }
        // beta.27 导入/分幅即整图提取层高表，按分幅楼层预填层高
        // （无分幅时走整图工程参数口径），冲突候选进常显提示
        let storey_note = self.prefill_storey_heights(None, true);
        if self.sheet_scopes.is_empty() {
            if !storey_note.is_empty() {
                self.status_text = format!("{}；{storey_note}", self.status_text);
            }
            return;
        }
        let kinds: Vec<SheetKind> = self
            .sheet_scopes
            .iter()
            .map(|sc| classify_sheet_kind(&cad, sc).0)
            .collect();
        let pick = kinds
            .iter()
            .position(|k| *k == SheetKind::Plan)
            .or_else(|| kinds.iter().position(|k| *k != SheetKind::Excluded));
        if let Some(i) = pick {
            self.active_scope = Some(i);
            let excluded = kinds.iter().filter(|k| **k == SheetKind::Excluded).count();
            self.status_text = format!(
                "已分幅 {} 幅，排除 {} 幅，默认算「{}」{}",
                self.sheet_scopes.len(),
                excluded,
                self.sheet_scopes[i].name,
                if storey_note.is_empty() {
                    String::new()
                } else {
                    format!("；{storey_note}")
                }
            );
            // 楼层/层高输入框跟随选定分幅（含图名/层高表预填值）
            self.scope_floor_input = self.sheet_scopes[i].floor.clone();
            self.scope_height_input = self.sheet_scopes[i]
                .storey_height_m
                .map(|v| format!("{v}"))
                .unwrap_or_default();
            self.scope_floor_count_input = self.sheet_scopes[i]
                .floor_count
                .map(|v| format!("{v}"))
                .unwrap_or_default();
            self.sync_sheet_scopes_into_doc();
        }
    }

    /// 重算待确认队列/图块计数缓存（仅图纸、单位、语义、排除集变化时调用）
    fn refresh_cad_caches(&mut self) {
        match &self.cad_doc {
            Some(cad) => {
                self.cad_uncertain_cache = uncertain_items(cad);
                self.cad_block_counts_cache = count_blocks(cad, &self.cad_excluded_blocks);
            }
            None => {
                self.cad_uncertain_cache.clear();
                self.cad_block_counts_cache.clear();
            }
        }
    }

    /// 运行公式检查并缓存结果（按钮/进入汇总页时调用，不随渲染重算）
    fn run_formula_check(&mut self) {
        self.check_issues = check_project(&self.doc);
        self.check_ran = true;
        self.check_panel_hidden = false;
        let errs = self.check_issues.iter().filter(|i| i.is_error()).count();
        let warns = self.check_issues.len() - errs;
        self.status_text = if self.check_issues.is_empty() {
            "公式检查完成：未发现问题".into()
        } else {
            format!("公式检查完成：{errs} 个错误、{warns} 个警告（点问题旁「定位」跳到对应行）")
        };
    }

    /// 按标签复用或新建量测记录，返回 (记录, 是否已存在)
    fn upsert_measurement(
        &mut self,
        drawing_id: &str,
        layer: &str,
        kind: MeasureKind,
        value: f64,
        unit: &str,
        label: String,
    ) -> (MeasurementRecord, bool) {
        if let Some(m) = self.doc.measurements.iter_mut().find(|m| m.label == label) {
            m.raw_value = value;
            m.kind = kind;
            m.unit = unit.to_string();
            return (m.clone(), true);
        }
        let meas = MeasurementRecord {
            id: self.next_measurement_id(drawing_id),
            drawing_id: drawing_id.to_string(),
            layer: layer.to_string(),
            kind,
            raw_value: value,
            unit: unit.to_string(),
            label,
        };
        self.doc.measurements.push(meas.clone());
        (meas, false)
    }
    fn restore_drawing_at(&mut self, idx: usize) {
        if let Some(saved) = self.doc.drawings.get(idx).cloned() {
            match CadDocument::from_json(&saved.payload_json) {
                Ok(mut cad) => {
                    // 旧文件兼容：payload 无 scale（默认 mm）但旧字段标记为 m 时，按手动 m 恢复
                    if !saved.unit_mm_to_m
                        && (cad.scale - 0.001).abs() < 1e-12
                        && cad.unit_source == gcsp_cad::UnitSource::Inferred
                    {
                        cad.set_manual_unit(DrawingUnit::Meter);
                    }
                    self.active_drawing_idx = Some(idx);
                    self.cad_mm_to_m = (cad.scale - 0.001).abs() < 1e-12;
                    self.cad_doc = Some(cad);
                    // 恢复该图纸自己的分幅清单与选定分幅（切图纸不串幅）
                    self.restore_sheet_scopes_from_doc();
                    self.auto_select_plan_scope();
                    self.cad_focus_bounds = None;
                    self.cad_selected_region = None;
                    self.cad_measure_first = None;
                    self.cad_pending = None;
                    self.cad_excluded_blocks.clear();
                    self.cad_zoom = 1.0;
                    self.cad_pan_x = 0.0;
                    self.cad_pan_y = 0.0;
                    self.cad_invalidate_frame_view();
                    self.refresh_cad_caches();
                    self.rerender_cad_preview();
                }
                Err(e) => self.status_text = e,
            }
        }
    }

    fn next_measurement_id(&self, drawing_id: &str) -> String {
        let mut max_n = 0usize;
        let prefix = format!("{drawing_id}_M");
        for m in &self.doc.measurements {
            if let Some(rest) = m.id.strip_prefix(&prefix) {
                if let Ok(n) = rest.parse::<usize>() {
                    max_n = max_n.max(n);
                }
            }
        }
        format!("{prefix}{:03}", max_n + 1)
    }

    fn active_drawing_id(&self) -> String {
        self.active_drawing_idx
            .and_then(|i| self.doc.drawings.get(i))
            .map(|d| d.id.clone())
            .unwrap_or_else(|| "D01".into())
    }

    fn refresh_wizard_preview(&mut self) {
        let (_, target_lvl, _) = self.target_insert_pos_and_level();
        let rows = self.wizard_kind.build_rows(target_lvl, &self.wizard_vals);
        let tmp_doc = ProjectDoc {
            schema_version: 2,
            project_name: String::new(),
            expr_decimals: self.doc.expr_decimals,
            total_decimals: self.doc.total_decimals,
            rows: rows.clone(),
            drawings: Vec::new(),
            measurements: self.doc.measurements.clone(),
            mappings: Vec::new(),
            custom_templates: Vec::new(),
            parameters: self.doc.parameters.clone(),
            diff_records: Vec::new(),
            layer_assignments: Vec::new(),
            sheets: self.doc.sheets.clone(),
            folders: self.doc.folders.clone(),
            active_sheet_id: self.doc.active_sheet_id.clone(),
        };
        let evals = evaluate_tree(&tmp_doc);
        let mut lines = Vec::new();
        for (r, ev) in rows.iter().zip(evals.iter()) {
            let val_s = ev
                .subtotal
                .as_ref()
                .map(|v| format!("{} {}", fmt_qty(*v, self.doc.total_decimals), r.unit))
                .unwrap_or_else(|e| e.clone());
            lines.push(format!("• {} = {val_s}", r.name));
        }
        self.wizard_preview = lines.join("\n");
    }

    fn load_row_into_draft(&mut self, row_idx: usize) {
        if let Some(row) = self.doc.rows.get(row_idx).cloned() {
            // v1.3.0-beta.1 选中逐笔行即同步段高亮（切图纸页可见
            // 圈段）与段卡输入草稿；选中非逐笔行清段高亮。
            self.cad_highlight_segment = row.seg.clone();
            let key = row.seg.as_ref().map(|sg| (row_idx, sg.id.clone()));
            if self.seg_edit_key != key {
                self.seg_edit_key = key;
                self.seg_manual_w_input.clear();
                self.seg_manual_h_input.clear();
                match &row.seg {
                    Some(sg) => {
                        self.seg_manual_m3_input = if sg.manual_deduction_m3 > 1e-9 {
                            format!("{:.4}", sg.manual_deduction_m3)
                        } else {
                            String::new()
                        };
                        self.seg_manual_note_input = sg.manual_deduction_note.clone();
                        self.seg_manual_type = seg_manual_type_idx(
                            sg.manual_deduction_kind,
                            &sg.manual_deduction_note,
                        );
                        self.seg_manual_source_input = sg.manual_deduction_source_key.clone();
                        self.seg_height_input =
                            sg.height_m.map(|h| format!("{h}")).unwrap_or_default();
                        self.seg_thickness_input = sg
                            .manual_thickness_m
                            .map(|t| format!("{}", (t * 1000.0).round() as i64))
                            .unwrap_or_default();
                    }
                    None => {
                        self.seg_manual_m3_input.clear();
                        self.seg_manual_note_input.clear();
                        self.seg_manual_source_input.clear();
                        self.seg_manual_type = 2;
                        self.seg_height_input.clear();
                        self.seg_thickness_input.clear();
                    }
                }
            }
            self.draft = DraftRow {
                specialty: row.specialty,
                var_name: row.var_name,
                location: row.location,
                name: row.name,
                formula: row.formula,
                count_expr: row.count_expr,
                unit: row.unit,
                note: row.note,
                item_code: row.item_code,
                item_feature: row.item_feature,
                custom_code: row.custom_code,
            };
        }
    }

    fn sync_draft_and_recalc(&mut self, is_formula_edit: bool) {
        if let Some(idx) = self.selected_row_idx {
            if let Some(existing) = self.doc.rows.get(idx).cloned() {
                if existing.locked {
                    // 锁定行拒绝编辑：草稿回退到行内原值
                    self.status_text = format!("行「{}」已锁定，先点「解锁」再编辑", existing.name);
                    self.load_row_into_draft(idx);
                    return;
                }
                let manual_override = existing.manual_override
                    || (is_formula_edit && existing.source_measurement_id.is_some());
                let review_status = if is_formula_edit && existing.source_measurement_id.is_some() {
                    ReviewStatus::ManualOverride
                } else {
                    existing.review_status
                };
                self.doc.rows[idx] = CalcRow {
                    kind: existing.kind,
                    level: existing.level,
                    collapsed: existing.collapsed,
                    specialty: self.draft.specialty,
                    var_name: self.draft.var_name.trim().to_string(),
                    location: self.draft.location.clone(),
                    exclude_from_total: existing.exclude_from_total,
                    name: self.draft.name.clone(),
                    formula: self.draft.formula.clone(),
                    count_expr: self.draft.count_expr.clone(),
                    unit: self.draft.unit.clone(),
                    note: self.draft.note.clone(),
                    source_measurement_id: existing.source_measurement_id,
                    source_label: existing.source_label,
                    manual_override,
                    review_status,
                    locked: existing.locked,
                    floor: existing.floor,
                    item_code: self.draft.item_code.trim().to_string(),
                    item_feature: self.draft.item_feature.clone(),
                    custom_code: self.draft.custom_code.trim().to_string(),
                    override_reason: existing.override_reason,
                    seg: existing.seg,
                    sheet_id: existing.sheet_id,
                };
                self.is_dirty = true;
                self.recalc_cache();
            }
        }
    }

    fn selected_is_group(&self) -> bool {
        self.selected_row_idx
            .and_then(|i| self.doc.rows.get(i))
            .map(|r| r.kind == RowKind::Group)
            .unwrap_or(false)
    }

    fn target_insert_pos_and_level(&self) -> (usize, u8, Specialty) {
        if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
            let r = &self.doc.rows[idx];
            if r.kind == RowKind::Group {
                (
                    (idx + 1).min(self.doc.rows.len()),
                    (r.level + 1).min(3),
                    r.specialty,
                )
            } else {
                ((idx + 1).min(self.doc.rows.len()), r.level, r.specialty)
            }
        } else {
            (self.doc.rows.len(), 1, Specialty::Civil)
        }
    }

    /// 模板抽屉「目标分部」显示名：选中分部行显示该分部，选中
    /// 明细行显示其所属分部（向上找最近的更浅层分组），未选中
    /// 或无所属分部时明示。v1.2.0 显示的是明细行名（如「200厚
    /// 砌体墙」），与「目标分部」文案不符，v1.2.1 修正。
    /// 目标分部（None=未选中，抽屉状态条琥珀提示并禁用确认）
    fn target_division(&self) -> Option<String> {
        let idx = self.selected_row_idx.filter(|&i| i < self.doc.rows.len())?;
        let row = &self.doc.rows[idx];
        let clean = |name: &str| name.split('#').next().unwrap_or(name).trim().to_string();
        if row.kind == RowKind::Group {
            return Some(clean(&row.name));
        }
        for i in (0..idx).rev() {
            let r = &self.doc.rows[i];
            if r.kind == RowKind::Group && r.level < row.level {
                return Some(clean(&r.name));
            }
        }
        None
    }

    /// 公式中引用工程参数：已在参数表定义则引用参数名（改参数全表联动），
    /// 未定义则用默认字面量占位（注释里仍标明参数名，方便日后改引用）。
    fn param_ref(&self, name: &str, default_literal: &str) -> String {
        match self.doc.parameter_value(name) {
            Some(v) if v.is_finite() => name.to_string(),
            _ => default_literal.to_string(),
        }
    }

    /// beta.19 评审：墙/柱闭合环是平面截面，手动拾取入表生成
    /// 截面×层高 m³（不再是 m² 闭合面积）。墙备注写明窗下墙/过梁
    /// 以上部分不在截面内。非墙/柱返回 None 走原路径。
    fn section_volume_row(
        &self,
        lvl: u8,
        spec: Specialty,
        layer: &str,
        meas: &MeasurementRecord,
        name_hint: &str,
    ) -> Option<CalcRow> {
        if meas.kind != MeasureKind::Area {
            return None;
        }
        let (item, note) = match classify_layer_category(layer) {
            ComponentCategory::ConcreteWall => (
                format!("混凝土墙({name_hint})"),
                "混凝土墙闭合环为平面截面，体积=截面×层高；注意：墙线在门窗处断开时，窗下墙与过梁以上部分不在此截面面积内，须另行补算；抹灰为 m² 另建行",
            ),
            ComponentCategory::Wall => (
                format!("砌体墙({name_hint})"),
                "墙闭合环为平面截面，体积=截面×层高；注意：墙线在门窗处断开时，窗下墙与过梁以上部分不在此截面面积内，须另行补算；抹灰为 m² 另建行",
            ),
            ComponentCategory::Column => (
                format!("柱混凝土体积({name_hint})"),
                "柱闭合环为平面截面，体积=截面×层高（柱高按层高，请按实际改）；柱模板为 m² 另建行",
            ),
            _ => return None,
        };
        let h = self.param_ref("层高", "3.0[层高,请按实际改]");
        let mut row = CalcRow::item_from_measurement(
            lvl,
            spec,
            item,
            format!("{}[截面]*{h}[层高]", meas.id),
            "m³",
            note,
            meas,
        );
        row.review_status = ReviewStatus::Pending;
        Some(row)
    }

    /// 生成不与现有行 var_name 冲突的变量名（房间地面联动行用）
    fn unique_var_name(&self, base: &str, extra_rows: &[CalcRow]) -> String {
        let taken = |n: &str| {
            self.doc
                .rows
                .iter()
                .chain(extra_rows.iter())
                .any(|r| r.var_name.trim() == n)
        };
        if !taken(base) {
            return base.to_string();
        }
        for i in 2..100 {
            let cand = format!("{base}_{i}");
            if !taken(&cand) {
                return cand;
            }
        }
        format!("{base}_x")
    }

    /// 参数值草稿与 doc.parameters 对齐（打开面板/增删参数后调用）
    fn refresh_param_drafts(&mut self) {
        self.param_value_drafts = self
            .doc
            .parameters
            .iter()
            .map(|p| {
                if p.value == p.value.trunc() && p.value.abs() < 1e15 {
                    format!("{}", p.value as i64)
                } else {
                    format!("{}", p.value)
                }
            })
            .collect();
    }

    /// 新增工程参数（预设或自定义）到 doc.parameters；同名预设不重复添加
    fn add_project_param(&mut self, preset: Option<usize>) {
        let (name, value, unit, note) = match preset.and_then(|i| PARAM_PRESETS.get(i)) {
            Some(&(n, v, u, note)) => (
                n.to_string(),
                v.parse::<f64>().unwrap_or(0.0),
                u.to_string(),
                note.to_string(),
            ),
            None => {
                let mut n = self.doc.parameters.len() + 1;
                let mut cand = format!("参数{n}");
                while self.doc.parameters.iter().any(|p| p.name.trim() == cand)
                    || self.doc.rows.iter().any(|r| r.var_name.trim() == cand)
                {
                    n += 1;
                    cand = format!("参数{n}");
                }
                (cand, 1.0, String::new(), "自定义参数".to_string())
            }
        };
        if self.doc.parameters.iter().any(|p| p.name.trim() == name) {
            self.show_params = true;
            self.refresh_param_drafts();
            self.status_text = format!("工程参数「{name}」已存在，直接在参数表中改值即可");
            return;
        }
        self.push_undo();
        self.doc
            .parameters
            .push(ProjectParameter::new(name.clone(), value, unit).with_note(note));
        self.show_params = true;
        self.refresh_param_drafts();
        self.is_dirty = true;
        self.recalc_cache();
        self.status_text =
            format!("已添加工程参数「{name}」：在参数表中改值，引用该参数名的公式自动联动");
    }

    /// 删除工程参数（按下标）
    fn delete_project_param(&mut self, idx: usize) {
        let Some(param) = self.doc.parameters.get(idx).cloned() else {
            return;
        };
        self.push_undo();
        self.doc.parameters.remove(idx);
        self.refresh_param_drafts();
        self.is_dirty = true;
        self.recalc_cache();
        self.status_text = format!(
            "已删除工程参数「{}」（引用该参数名的公式将报错，请一并修改）",
            param.name
        );
    }

    /// 定位到计算书行：清搜索/筛选、展开分组、选中并切到计算书页
    fn locate_row_in_table(&mut self, idx: usize) {
        if idx >= self.doc.rows.len() {
            return;
        }
        self.row_search.clear();
        self.row_status_filter = RowStatusFilter::All;
        self.focus_only = false;
        for r in &mut self.doc.rows {
            if r.kind == RowKind::Group {
                r.collapsed = false;
            }
        }
        self.recalc_cache();
        self.selected_row_idx = Some(idx);
        self.load_row_into_draft(idx);
        self.tab = WorkspaceTab::TreeTable;
    }

    /// 当前选中逐笔行 (行下标, 段记录)；未选中/非逐笔行返回 None。
    fn selected_seg_row(&self) -> Option<(usize, WallSegmentRecord)> {
        let idx = self.selected_row_idx?;
        let seg = self.doc.rows.get(idx)?.seg.clone()?;
        Some((idx, seg))
    }

    /// 段编辑后统一收尾：重算、草稿/高亮同步、标脏（Ctrl+S 保存、
    /// Ctrl+Z 逐步撤销由调用方 push_undo 保证）。
    fn after_seg_edit(&mut self, idx: usize) {
        self.is_dirty = true;
        self.recalc_cache();
        self.load_row_into_draft(idx);
        self.rerender_cad_preview();
    }

    /// 应用人工扣减（m³ + 说明）：即时改公式[人工扣减]项并落
    /// 段记录，重新生成时按段 ID 回填；与自动扣减分开记账防双扣。
    fn apply_seg_manual(&mut self, m3: f64, note: String) {
        let Some((idx, seg)) = self.selected_seg_row() else {
            self.status_text =
                "人工扣减：请先选中逐笔墙段行（W001…），再在右栏「选中」页段卡填写".into();
            return;
        };
        if self.doc.rows[idx].locked {
            self.status_text = format!("墙段{}行已锁定，先解锁再改人工扣减", seg.id);
            return;
        }
        if !m3.is_finite() || m3 < 0.0 {
            self.status_text = "人工扣减须为不小于 0 的数值（m³）".into();
            return;
        }
        // 类型/来源键落段记录专用字段；说明去掉旧【类型】前缀
        let note = {
            let body = note.trim();
            SEG_MANUAL_TYPES
                .iter()
                .find_map(|t| body.strip_prefix(&format!("【{t}】")))
                .unwrap_or(body)
                .trim()
                .to_string()
        };
        self.push_undo();
        let row = &mut self.doc.rows[idx];
        row.formula = seg_formula_set_manual_deduction(&row.formula, m3);
        if let Some(s) = &mut row.seg {
            s.manual_deduction_m3 = m3;
            s.manual_deduction_note = if m3 > 1e-9 {
                note.clone()
            } else {
                String::new()
            };
            s.manual_deduction_kind = seg_manual_kind(self.seg_manual_type);
            s.manual_deduction_source_key = if m3 > 1e-9 {
                self.seg_manual_source_input.trim().to_string()
            } else {
                String::new()
            };
        }
        apply_seg_edit_note(row);
        self.after_seg_edit(idx);
        self.status_text = if m3 > 1e-9 {
            format!(
                "墙段{}人工扣减 {m3:.4}m³ 已计入公式[人工扣减]（与自动扣减分开记账，不与洞口/柱重叠双扣；Ctrl+S 保存、Ctrl+Z 撤销，重新生成按段ID回填）",
                seg.id
            )
        } else {
            format!("墙段{}人工扣减已清除", seg.id)
        };
    }

    /// 应用/清除逐段高度：Some(h) 公式高度因子换 `[逐段墙高]`
    /// （不再扣梁高）；None 按生成时捕获的组净高因子还原。
    fn apply_seg_height(&mut self, height: Option<f64>) {
        let Some((idx, seg)) = self.selected_seg_row() else {
            self.status_text = "逐段高度：请先选中逐笔墙段行（W001…）".into();
            return;
        };
        if self.doc.rows[idx].locked {
            self.status_text = format!("墙段{}行已锁定，先解锁再改逐段高度", seg.id);
            return;
        }
        let new_expr = match height {
            Some(h) => {
                if !h.is_finite() || h <= 0.0 || h > 30.0 {
                    self.status_text = "逐段高度须为 0~30m 的数值".into();
                    return;
                }
                let hs = format!("{h:.4}");
                let hs = hs.trim_end_matches('0').trim_end_matches('.');
                format!("{hs}[逐段墙高]")
            }
            None => {
                if seg.default_height_expr.trim().is_empty() {
                    self.status_text = format!(
                        "墙段{}无组净高因子记录（旧数据），无法直接还原；请重新生成自动算量后再清除逐段高度",
                        seg.id
                    );
                    return;
                }
                seg.default_height_expr.clone()
            }
        };
        if seg_formula_height_expr(&self.doc.rows[idx].formula).is_none() {
            self.status_text = format!(
                "墙段{}公式已被人工改写（无标准高度因子），逐段高度未应用；请改公式或重新生成后再设",
                seg.id
            );
            return;
        }
        self.push_undo();
        let row = &mut self.doc.rows[idx];
        row.formula = seg_formula_set_height_expr(&row.formula, &new_expr);
        if let Some(s) = &mut row.seg {
            s.height_m = height;
        }
        apply_seg_edit_note(row);
        self.after_seg_edit(idx);
        self.status_text = match height {
            Some(h) => format!(
                "墙段{}逐段高度 {h:.2}m 已计入公式[逐段墙高]（不再扣梁高；Ctrl+S 保存、Ctrl+Z 撤销，重新生成按段ID回填）",
                seg.id
            ),
            None => format!("墙段{}已恢复组净高口径（层高-梁高）", seg.id),
        };
    }

    /// 应用/清除人工改墙厚（第3批）：Some(t) 按新厚计量、
    /// 洞口扣减体积按新旧厚比例换算（公式项+段记录自动扣
    /// 明细同步缩放）；None 恢复图示厚。图示厚存段记录
    /// thickness_m 不覆盖，重新生成回填校验比对图示厚、
    /// 人工厚保留（core refill_segment_state）。
    fn apply_seg_thickness(&mut self, thickness: Option<f64>) {
        let Some((idx, seg)) = self.selected_seg_row() else {
            self.status_text = "改墙厚：请先选中逐笔墙段行（W001…）".into();
            return;
        };
        if self.doc.rows[idx].locked {
            self.status_text = format!("墙段{}行已锁定，先解锁再改墙厚", seg.id);
            return;
        }
        let drawing_t = seg.thickness_m;
        if !drawing_t.is_finite() || drawing_t <= 0.0 {
            self.status_text = format!(
                "墙段{}无图示墙厚记录，无法改墙厚；请重新生成自动算量后再改",
                seg.id
            );
            return;
        }
        // 与图示厚相同（0.5mm 内）视为恢复图示厚，不留人工标记
        let manual = thickness.filter(|t| (t - drawing_t).abs() > 0.0005);
        if let Some(t) = manual
            && (!t.is_finite() || t < 0.03 || t > 2.0)
        {
            self.status_text = "改墙厚须为 30~2000mm 的数值".into();
            return;
        }
        let old_eff = seg.effective_thickness_m();
        let new_eff = manual.unwrap_or(drawing_t);
        if (new_eff - old_eff).abs() <= 0.0005
            && manual.is_some() == seg.manual_thickness_m.is_some()
        {
            self.status_text = format!(
                "墙段{}墙厚已是{}mm，未改动",
                seg.id,
                (new_eff * 1000.0).round() as i64
            );
            return;
        }
        let Some(new_formula) = seg_formula_set_thickness(
            &self.doc.rows[idx].formula,
            old_eff,
            new_eff,
            manual.is_some(),
        ) else {
            self.status_text = format!(
                "墙段{}公式已被人工改写（无标准墙厚因子），改墙厚未应用；请改公式或重新生成后再设",
                seg.id
            );
            return;
        };
        self.push_undo();
        let ratio = new_eff / old_eff;
        let old_mm = (old_eff * 1000.0).round() as i64;
        let new_mm = (new_eff * 1000.0).round() as i64;
        let row = &mut self.doc.rows[idx];
        row.formula = new_formula;
        // 行名/特征中的墙厚同步（只换首个「NNN厚」）
        for text in [&mut row.name, &mut row.item_feature] {
            let old_tag = format!("{old_mm}厚");
            if let Some(pos) = text.find(&old_tag) {
                text.replace_range(pos..pos + old_tag.len(), &format!("{new_mm}厚"));
            }
        }
        if let Some(s) = &mut row.seg {
            s.manual_thickness_m = manual;
            // 洞口自动扣明细同步按比例换算，与公式同源
            for d in &mut s.auto_deductions {
                if d.kind == AutoDeductionKind::Opening {
                    d.amount_m3 *= ratio;
                }
            }
            s.updated_at = local_now_string();
        }
        apply_seg_edit_note(row);
        // 草稿同步（同行不重置草稿的 seg_edit_key 机制下手动对齐）
        self.seg_thickness_input = manual
            .map(|t| format!("{}", (t * 1000.0).round() as i64))
            .unwrap_or_default();
        self.after_seg_edit(idx);
        self.status_text = match manual {
            Some(t) => format!(
                "墙段{}已改墙厚{}mm（图示{}mm，洞口扣减体积已按新旧厚比例换算；Ctrl+S 保存、Ctrl+Z 撤销，重新生成保留）",
                seg.id,
                (t * 1000.0).round() as i64,
                (drawing_t * 1000.0).round() as i64
            ),
            None => format!(
                "墙段{}已恢复图示墙厚{}mm（洞口扣减已按比例换算回）",
                seg.id,
                (drawing_t * 1000.0).round() as i64
            ),
        };
    }

    /// 确认/取消确认本段：段记录 confirmed 与行红绿灯同步
    /// （已确认=绿灯已核对，未确认=红灯待核对；锁定/人工覆盖
    /// 行只切段标志不覆盖其状态）。
    fn toggle_seg_confirmed(&mut self) {
        let Some((idx, seg)) = self.selected_seg_row() else {
            self.status_text = "确认本段：请先选中逐笔墙段行（W001…）".into();
            return;
        };
        self.push_undo();
        let now = !seg.confirmed;
        let row = &mut self.doc.rows[idx];
        if let Some(s) = &mut row.seg {
            s.confirmed = now;
            s.updated_at = local_now_string();
            s.verified_at = if now {
                local_now_string()
            } else {
                String::new()
            };
        }
        if !row.locked && !row.manual_override {
            row.review_status = if now {
                ReviewStatus::Verified
            } else {
                ReviewStatus::Pending
            };
        }
        if now {
            row.note = row.note.replace("待核对：本段未确认", "本段已人工确认");
            row.item_feature = row.item_feature.replace("；本段未确认待核对", "");
        } else {
            row.note = row.note.replace("本段已人工确认", "待核对：本段未确认");
            if !row.item_feature.contains("本段未确认待核对") {
                row.item_feature.push_str("；本段未确认待核对");
            }
        }
        self.after_seg_edit(idx);
        self.status_text = if now {
            format!(
                "墙段{}已确认（绿灯已核对；重新生成按段ID保留确认状态）",
                seg.id
            )
        } else {
            format!("墙段{}已取消确认（红灯待核对）", seg.id)
        };
    }

    /// 人工中点拆分：本段拆为 a/b 两段（长度各半、端点取中点、
    /// 公式扣减字面量各半、量测同步新建），总量不变；段记录
    /// split_parent 记原段 ID，重新生成时按拆分叶段展开回填
    /// （人工扣减/高度/确认各叶独立保留）。
    fn split_selected_segment(&mut self) {
        let Some((idx, seg)) = self.selected_seg_row() else {
            self.status_text = "拆分段：请先选中逐笔墙段行（W001…）".into();
            return;
        };
        if self.doc.rows[idx].locked {
            self.status_text = format!("墙段{}行已锁定，先解锁再拆分", seg.id);
            return;
        }
        if seg.length_m <= 0.02 {
            self.status_text = format!("墙段{}长 {:.2}m 太短，不拆分", seg.id, seg.length_m);
            return;
        }
        // 新段 ID 防撞：同图纸同图幅已有 W001a 时继续加后缀
        let taken: HashSet<String> = self
            .doc
            .rows
            .iter()
            .filter_map(|r| r.seg.as_ref())
            .filter(|s| s.drawing_id == seg.drawing_id && s.scope_tag == seg.scope_tag)
            .map(|s| s.id.clone())
            .collect();
        let mut suffix = "a".to_string();
        while taken.contains(&format!("{}{suffix}", seg.id))
            || taken.contains(&format!("{}b", seg.id))
        {
            suffix.push('a');
        }
        let id_a = format!("{}{suffix}", seg.id);
        let id_b = format!("{}b", seg.id);
        let root_parent = if seg.split_parent.is_empty() {
            seg.id.clone()
        } else {
            seg.split_parent.clone()
        };
        let half_len = seg.length_m / 2.0;
        let mid = match (seg.a, seg.b) {
            (Some(a), Some(b)) => Some(((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)),
            _ => None,
        };
        self.push_undo();
        let orig = self.doc.rows[idx].clone();
        // 两半段量测：克隆原量测换新 id/半长/标签，公式引用同步
        let mut new_meas_ids: Vec<Option<String>> = Vec::new();
        for (new_id, _) in [(&id_a, 0), (&id_b, 1)] {
            let mid_opt = orig.source_measurement_id.as_ref().and_then(|mid| {
                self.doc
                    .measurements
                    .iter()
                    .find(|m| &m.id == mid)
                    .cloned()
                    .map(|mut m| {
                        let new_mid = self.next_measurement_id(&m.drawing_id);
                        m.id = new_mid.clone();
                        m.raw_value = half_len;
                        m.label = m.label.replace(
                            &format!("墙段{}中心线长", seg.id),
                            &format!("墙段{new_id}中心线长"),
                        );
                        self.doc.measurements.push(m);
                        new_mid
                    })
            });
            new_meas_ids.push(mid_opt);
        }
        let make_half = |new_id: &str,
                         a: Option<(f64, f64)>,
                         b: Option<(f64, f64)>,
                         meas_id: &Option<String>|
         -> CalcRow {
            let mut row = orig.clone();
            if !row.name.contains(&seg.id) {
                row.name = format!("{new_id} {}", row.name);
            }
            row.name = row.name.replacen(&seg.id, new_id, 1).replace(
                &format!("长{:.2}m", seg.length_m),
                &format!("长{half_len:.2}m"),
            );
            row.formula = seg_formula_halve_deductions(&row.formula);
            if let (Some(old_mid), Some(new_mid)) = (&orig.source_measurement_id, meas_id) {
                row.formula = row.formula.replace(old_mid, new_mid);
                row.source_measurement_id = Some(new_mid.clone());
            }
            row.source_label = Some(match (a, b) {
                (Some(p), Some(q)) => format!(
                    "墙段{new_id}，端点 ({:.1},{:.1})→({:.1},{:.1})（图纸坐标）",
                    p.0, p.1, q.0, q.1
                ),
                _ => format!("墙段{new_id}"),
            });
            row.note = row
                .note
                .replace(
                    &format!("墙段{}逐笔行", seg.id),
                    &format!("墙段{new_id}逐笔行"),
                )
                .replace(
                    &format!("来源绑定段ID {}", seg.id),
                    &format!("来源绑定段ID {new_id}"),
                )
                .replace(
                    &format!("中心线长 {:.3}m", seg.length_m),
                    &format!("中心线长 {half_len:.3}m"),
                );
            row.note.push_str(&format!(
                "；人工中点拆分自{}（两半段长各半、扣减各半，总量不变）",
                seg.id
            ));
            row.item_feature = row
                .item_feature
                .replace(&format!("段{}，", seg.id), &format!("段{new_id}，"));
            if let Some(s) = &mut row.seg {
                s.id = new_id.to_string();
                s.a = a;
                s.b = b;
                s.length_m = half_len;
                s.manual_deduction_m3 /= 2.0;
                s.split_parent = root_parent.clone();
                if !s.flags.iter().any(|f| f == "人工拆分") {
                    s.flags.push("人工拆分".to_string());
                }
            }
            row
        };
        let row_a = make_half(&id_a, seg.a, mid, &new_meas_ids[0]);
        let row_b = make_half(&id_b, mid, seg.b, &new_meas_ids[1]);
        self.doc.rows[idx] = row_a;
        self.doc.rows.insert(idx + 1, row_b);
        self.selected_row_idx = Some(idx);
        self.seg_edit_key = None;
        self.after_seg_edit(idx);
        self.status_text = format!(
            "墙段{}已中点拆分为 {id_a}/{id_b}（各长 {half_len:.2}m、扣减各半，总量不变；Ctrl+S 保存、Ctrl+Z 撤销，重新生成按拆分叶段展开）",
            seg.id
        );
    }

    /// 定位计算行的图纸来源（v1.3.0-beta.1 逐笔段优先）：
    /// 行带段记录且有端点几何时，切到来源图纸+来源图幅、画布
    /// 粗线圈出该段（中点标签 W001 L… T…）并 focus 到段范围，
    /// 右栏切「选中」页显示段卡；段记录无几何时明示未关联；
    /// 非逐笔行退回旧启发式（闭合环/墙厚+图层最长候选/整图层）。
    /// 无来源返回 false。
    fn locate_row_source_in_drawing(&mut self, idx: usize) -> bool {
        let Some(row) = self.doc.rows.get(idx).cloned() else {
            return false;
        };
        // ---- 逐笔段精确定位 ----
        if let Some(seg) = row.seg.clone() {
            self.selected_row_idx = Some(idx);
            self.load_row_into_draft(idx);
            self.cad_highlight_segment = Some(seg.clone());
            self.cad_side_tab = CadSideTab::Selected;
            self.tab = WorkspaceTab::Cad;
            self.settings.show_wizard = false;
            self.show_wizard_drawer = false;
            if !seg.has_geometry() {
                self.status_text = format!(
                    "{}；未关联段几何（无端点记录），无法在图上圈段——重新生成自动算量后可精确定位；段编辑在右栏「选中」页",
                    seg_summary_text(&seg)
                );
                self.rerender_cad_preview();
                return true;
            }
            // 切到来源图纸（段记录 drawing_id 优先，量测兜底）
            let drawing_id = if !seg.drawing_id.is_empty() {
                seg.drawing_id.clone()
            } else {
                row.source_measurement_id
                    .as_ref()
                    .and_then(|mid| {
                        self.doc
                            .measurements
                            .iter()
                            .find(|m| &m.id == mid)
                            .map(|m| m.drawing_id.clone())
                    })
                    .unwrap_or_default()
            };
            if let Some(d_pos) = self.doc.drawings.iter().position(|d| d.id == drawing_id) {
                if self.active_drawing_idx != Some(d_pos) || self.cad_doc.is_none() {
                    self.restore_drawing_at(d_pos);
                }
            }
            // 切到来源图幅（scope_tag 匹配；整图 tag 空则取消分幅）
            let scope_idx = if seg.scope_tag.is_empty() {
                None
            } else {
                self.sheet_scopes
                    .iter()
                    .position(|sc| scope_tag_for(sc) == seg.scope_tag)
            };
            if seg.scope_tag.is_empty() || scope_idx.is_some() {
                self.active_scope = scope_idx;
                if let Some(sc) = self.active_scope.and_then(|i| self.sheet_scopes.get(i)) {
                    self.scope_floor_input = sc.floor.clone();
                    self.scope_height_input = sc
                        .storey_height_m
                        .map(|v| format!("{v}"))
                        .unwrap_or_default();
                    self.scope_floor_count_input =
                        sc.floor_count.map(|v| format!("{v}")).unwrap_or_default();
                }
            }
            let (a, b) = (seg.a.unwrap(), seg.b.unwrap());
            let bounds = (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
            // pad 比例大一些：短段/竖段也留足上下文，min_span 防零宽
            self.cad_focus_bounds = Some(pad_bounds(bounds, 0.45, 800.0));
            // 第3批：只圈本段，不再整图层高亮
            self.cad_highlight_layer = None;
            self.geo_selected = None;
            self.rebar_selected = None;
            self.cad_zoom = 1.0;
            self.cad_pan_x = 0.0;
            self.cad_pan_y = 0.0;
            self.cad_view_changed();
            self.rerender_cad_preview();
            self.status_text = format!(
                "已在图纸中圈出{}（青绿粗线+铭牌{}；平移/缩放/切图幅保持高亮，点「清高亮」清除；右栏「选中」页可改人工扣减/高度/确认/拆分）",
                seg_summary_text(&seg),
                seg_canvas_label(&seg)
            );
            return true;
        }
        // ---- 旧启发式（非逐笔行）----
        let Some(mid) = row.source_measurement_id.clone() else {
            return false;
        };
        let Some(meas) = self.doc.measurements.iter().find(|m| m.id == mid).cloned() else {
            return false;
        };
        let Some(d_pos) = self
            .doc
            .drawings
            .iter()
            .position(|d| d.id == meas.drawing_id)
        else {
            return false;
        };
        self.restore_drawing_at(d_pos);
        self.cad_highlight_segment = None;
        // 来源标签含全局编号「闭合#N」时定位到该环，否则定位到整图层
        let region_no = meas
            .label
            .split("闭合#")
            .nth(1)
            .and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|t| t.parse::<usize>().ok());
        let hit = region_no.and_then(|n| {
            self.cad_doc.as_ref().and_then(|c| {
                closed_region_refs(c)
                    .into_iter()
                    .find(|r| r.number == n && r.layer == meas.layer)
            })
        });
        // beta.34 点来源跳图上对应墙段：几何候选在时按行名墙厚+
        // 量测图层匹配墙段并高亮定位；无候选退回闭合环/整图层
        let row_name = row.name.clone();
        let thick_mm: Option<f64> = row_name
            .split('厚')
            .next()
            .and_then(|pre| {
                let digits: String = pre
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                digits.parse::<f64>().ok()
            })
            .filter(|v| *v >= 50.0 && *v <= 600.0);
        let geo_hit = self
            .geo_candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.kind == GeoKind::Wall)
            .filter(|(_, c)| {
                meas.layer.is_empty()
                    || meas.layer.split('/').any(|l| l.trim() == c.layer)
                    || c.layer == meas.layer
            })
            .filter(|(_, c)| thick_mm.is_none_or(|t| (c.width_m * 1000.0 - t).abs() <= 30.0))
            .max_by(|a, b| {
                a.1.length_m
                    .partial_cmp(&b.1.length_m)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, c)| (i, c.bounds, c.layer.clone()));
        match (geo_hit, hit) {
            (Some((gi, bounds, layer)), _) => {
                self.geo_selected = Some(gi);
                self.rebar_selected = None;
                self.cad_highlight_layer = Some(layer);
                self.cad_focus_bounds = Some(pad_bounds(bounds, 0.35, 1.0));
                self.cad_zoom = 1.0;
                self.cad_pan_x = 0.0;
                self.cad_pan_y = 0.0;
                self.cad_view_changed();
            }
            (None, Some(r)) => self.focus_cad_region(&r.layer.clone(), r.region_index),
            (None, None) => self.focus_cad_layer(&meas.layer.clone()),
        }
        self.selected_row_idx = Some(idx);
        self.load_row_into_draft(idx);
        self.tab = WorkspaceTab::Cad;
        self.settings.show_wizard = false;
        self.show_wizard_drawer = false;
        self.rerender_cad_preview();
        self.status_text = format!(
            "已在图纸中定位来源（红色编号徽章）: {}（该行未关联逐笔段几何，为启发式定位）",
            meas.label
        );
        true
    }

    fn branch_range(&self, g_idx: usize) -> std::ops::Range<usize> {
        let n = self.doc.rows.len();
        if g_idx >= n {
            return 0..n;
        }
        let g_lvl = self.doc.rows[g_idx].level;
        let g_sheet = self.doc.effective_sheet_id(&self.doc.rows[g_idx]);
        let mut end = g_idx + 1;
        while end < n
            && self.doc.rows[end].level > g_lvl
            && self.doc.effective_sheet_id(&self.doc.rows[end]) == g_sheet
        {
            end += 1;
        }
        g_idx..end
    }

    /// beta.34 本分部全部标为已核对：选中行所属顶层分部（或
    /// 选中分组本身）下全部明细置 Verified（错误行不改，仍报错；
    /// 锁定/人工覆盖行保留原状态不覆盖）。返回改动行数。
    fn verify_current_division(&mut self) -> usize {
        let Some(sel) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) else {
            return 0;
        };
        // 顶层分部：向上找 level0 分组；选中本身是分组则用其分支
        let mut root = sel;
        if self.doc.rows[sel].kind != RowKind::Group || self.doc.rows[sel].level != 0 {
            for i in (0..=sel).rev() {
                let r = &self.doc.rows[i];
                if r.kind == RowKind::Group && r.level == 0 {
                    root = i;
                    break;
                }
                if r.kind == RowKind::Group {
                    root = i;
                }
            }
        }
        let range = self.branch_range(root);
        let mut changed = 0usize;
        for i in range {
            let is_err = self
                .cached_evals
                .get(i)
                .is_some_and(|e| e.subtotal.is_err());
            let row = &mut self.doc.rows[i];
            if row.kind == RowKind::Item
                && !is_err
                && !row.locked
                && !row.manual_override
                && row.review_status != ReviewStatus::Verified
            {
                row.review_status = ReviewStatus::Verified;
                changed += 1;
            }
        }
        if changed > 0 {
            self.is_dirty = true;
            self.recalc_cache();
        }
        changed
    }

    fn load_wizard_defaults(&mut self, kind: WizardKind) {
        self.wizard_kind = kind;
        let f = kind.fields();
        self.wizard_vals = [
            f[0].1.to_string(),
            f[1].1.to_string(),
            f[2].1.to_string(),
            f[3].1.to_string(),
            f[4].1.to_string(),
        ];
        self.refresh_wizard_preview();
    }

    fn fx_status_text(&self) -> String {
        if self.selected_is_group() {
            return "分部汇总".into();
        }
        if let Some(idx) = self.selected_row_idx {
            if let Some(ev) = self.cached_evals.get(idx) {
                return match &ev.subtotal {
                    Ok(sub_v) => {
                        let row = &self.doc.rows[idx];
                        let ov = if row.manual_override {
                            " ⚠人工覆盖"
                        } else {
                            ""
                        };
                        let lock = if row.locked { " 🔒" } else { "" };
                        format!(
                            "= {} {}{ov} [{}]{lock}",
                            fmt_qty(*sub_v, self.doc.total_decimals),
                            self.draft.unit,
                            row.effective_review_status(false).label()
                        )
                    }
                    Err(e) => format!("错误: {e}"),
                };
            }
        }
        String::new()
    }

    // ---------- 小屏适配（派生 effective 值，不改用户 settings） ----------
    /// 可用宽度 DIP：优先窗口客户区实测；尚未取得（启动初期）时用
    /// 现有布局状态推导（边距+左栏+分隔+画布/表格+右栏），推导值
    /// 按完整布局估算，不会误触发窄屏折叠。
    fn avail_width_dip(&self) -> f64 {
        if self.client_size_dip.0 > 0.0 {
            return self.client_size_dip.0;
        }
        let left = if self.sidebar_collapsed {
            0.0
        } else {
            self.settings.left_width.clamp(216.0, 360.0) + 8.0
        };
        let right = 0.0;
        let table_w: f64 = self.settings.col_widths.iter().sum::<f64>() + 150.0 + 92.0 + 24.0;
        // 未实测前不误触发窄屏折叠（启动初期短暂折叠再恢复更差）：
        // 推导值下限取阈值，窄屏只由真实客户区宽度触发。
        (16.0 + left + (self.cad_canvas_w + 12.0).max(table_w) + right).max(NARROW_W_DIP)
    }

    fn is_narrow(&self) -> bool {
        self.avail_width_dip() < NARROW_W_DIP
    }

    /// 窄屏自动折叠常用常量区（用户设置保留，拉宽恢复）
    fn eff_show_constants(&self) -> bool {
        self.settings.show_constants && !self.is_narrow()
    }

    /// 窄屏自动折叠公式模板区（右栏，用户设置保留，拉宽恢复）
    fn eff_show_wizard(&self) -> bool {
        // v1.2.0 图纸算量模式隐藏公式模板
        self.show_wizard_drawer && self.tab != WorkspaceTab::Cad
    }

    fn any_menu_open(&self) -> bool {
        self.show_new_menu || self.show_open_menu || self.show_more_buttons || self.show_tree_menu
    }

    fn close_menus(&mut self) {
        self.show_new_menu = false;
        self.show_open_menu = false;
        self.show_more_buttons = false;
        self.show_tree_menu = false;
    }

    fn eff_left_w(&self) -> f64 {
        if self.sidebar_collapsed {
            0.0
        } else {
            self.settings.left_width.clamp(216.0, 360.0)
        }
    }

    /// 中央区可用宽（扣除边距/左栏/分隔/右栏 effective 宽）
    fn eff_center_w(&self) -> f64 {
        // beta.34 模板抽屉覆盖式不扣；1.3.0第2批 行详情右栏
        // 占布局列（展开264/收起36，含8分隔），表格列宽随之收
        let right = if self.tab == WorkspaceTab::TreeTable {
            if self.show_detail_rail { 272.0 } else { 44.0 }
        } else {
            0.0
        };
        let left = self.eff_left_w() + if self.sidebar_collapsed { 0.0 } else { 8.0 };
        (self.avail_width_dip() - 16.0 - left - right).max(320.0)
    }

    /// 来源列实际显隐（设置开且有量测来源行才显示）；view 渲染与
    /// 列界命中共用，来源列宽影响公式列剩余宽，两处口径必须一致。
    fn eff_show_source_col(&self) -> bool {
        self.settings.show_source_col
            && self
                .doc
                .rows
                .iter()
                .any(|r| r.source_measurement_id.is_some())
    }

    /// beta.7 十一列实际显示宽（渲染/命中/高亮/单元格覆盖层
    /// 共用单一口径，core table_col_widths）：编号/部位/名称/
    /// 公式/件数/单位/工程量/引用/来源/状态/备注。cw 为
    /// settings 六列 effective 宽（窄屏压缩后），部位显隐/宽
    /// 走 settings 独立字段，与引用/来源/备注同机制。
    fn table_widths_with(&self, cw: &[f64; 6]) -> [f64; 11] {
        table_col_widths(
            cw,
            self.eff_center_w(),
            self.is_narrow(),
            self.eff_show_source_col(),
            self.settings.show_ref_col,
            self.settings.show_note_col,
            self.settings.note_col_width,
            self.settings.formula_col_width,
            self.settings.count_col_width,
            self.settings.source_col_width,
            self.settings.status_col_width,
            self.settings.show_location_col,
            self.settings.location_col_width,
        )
    }

    /// 列宽压缩：公式列自动剩余宽且中央区放不下「固定列+公式
    /// 下限 220」时，只把固定 settings 列（编号/名称/单位/工程
    /// 量/引用）下限以上部分按同一比例缩至下限（部位列不参与
    /// 压缩）。公式宽已固化（拖过列界）时不压缩，显式宽原样。
    fn eff_col_widths(&self) -> [f64; 6] {
        let user = self.settings.col_widths;
        if self.settings.formula_col_width > 0.0 {
            return user;
        }
        // 以未压缩宽试算：公式列是否被压到下限以下
        let trial = self.table_widths_with(&user);
        let raw_formula =
            self.eff_center_w() - TABLE_SCROLL_RESERVE - (trial.iter().sum::<f64>() - trial[3]);
        if raw_formula >= COL_DRAG_MIN_W[2] {
            return user;
        }
        // 需从固定列挤出 deficit：可压缩量 = 各固定列下限以上部分
        let deficit = COL_DRAG_MIN_W[2] - raw_formula;
        const FIXED_IDX: [usize; 5] = [0, 1, 3, 4, 5];
        let shrinkable: f64 = FIXED_IDX
            .iter()
            .map(|&i| {
                (user[i].clamp(COL_DRAG_MIN_W[i], COL_DRAG_MAX_W[i]) - COL_DRAG_MIN_W[i]).max(0.0)
            })
            .sum();
        if shrinkable <= 0.0 {
            return user;
        }
        let factor = (1.0 - deficit / shrinkable).clamp(0.0, 1.0);
        let mut out = user;
        for &i in &FIXED_IDX {
            let w = user[i].clamp(COL_DRAG_MIN_W[i], COL_DRAG_MAX_W[i]);
            out[i] = COL_DRAG_MIN_W[i] + (w - COL_DRAG_MIN_W[i]).max(0.0) * factor;
        }
        out
    }

    /// 十一列实际显示宽（渲染/命中/高亮共用，见 table_widths_with）。
    fn eff_table_widths(&self) -> [f64; 11] {
        self.table_widths_with(&self.eff_col_widths())
    }

    /// 表头列界命中：x 为表头覆盖层内坐标，返回 (显示列序 pos,
    /// 该列当前显示宽)。容差 ±7px。十一列右界全部可拖；隐藏列
    /// （宽 0）列界与相邻列重合必须跳过，否则会误拖不可见列。
    /// 多条列界同在容差内时取最近者。
    fn col_boundary_at(&self, x: f64) -> Option<(usize, f64)> {
        let widths = self.eff_table_widths();
        let boundaries = table_col_boundaries(&widths);
        let mut best: Option<(usize, f64, f64)> = None;
        for (pos, w) in widths.iter().enumerate() {
            let acc = boundaries[pos];
            if *w <= 0.0 {
                continue;
            }
            let dist = (x - acc).abs();
            if dist <= 7.0 && best.map(|(_, _, d)| dist < d).unwrap_or(true) {
                best = Some((pos, *w, dist));
            }
        }
        best.map(|(pos, w, _)| (pos, w))
    }

    /// 拖宽实时应用：列界 1:1 跟随光标（1px 取整）。
    /// - 公式列之前（编号/部位/名称）：改 settings 宽，公式
    ///   剩余宽吸收，列界跟随；窄屏压缩时编号/名称按压缩比
    ///   反算（部位不参与压缩，直接写）。
    /// - 公式列及件数往后各列：先把公式当前剩余宽固化为显式
    ///   宽（窄屏压缩中的固定列宽一并固化防跳变），此后十一
    ///   列全显式，拖哪列哪列变宽、列界随光标移动。
    fn apply_col_drag_to(&mut self, x: f64) {
        let Some((pos, start_x, start_w)) = self.col_drag else {
            return;
        };
        let desired = (start_w + (x - start_x))
            .clamp(COL_POS_MIN_W[pos], COL_POS_MAX_W[pos])
            .round();
        if pos < 3 {
            if pos == 2 {
                // beta.9 pos2=部位列独立 settings 宽（按字段存）
                if (desired - self.settings.location_col_width).abs() >= 0.5 {
                    self.settings.location_col_width = desired;
                }
                return;
            }
            // pos 0=编号→settings[0]，pos 1=名称→settings[1]
            let si = if pos == 0 { 0 } else { 1 };
            let eff = self.eff_col_widths()[si];
            let cur = self.settings.col_widths[si];
            let w = if eff < cur - 0.5 && cur > COL_DRAG_MIN_W[si] + 0.5 {
                let factor = (eff - COL_DRAG_MIN_W[si]) / (cur - COL_DRAG_MIN_W[si]);
                if factor > 0.05 {
                    COL_DRAG_MIN_W[si] + (desired - COL_DRAG_MIN_W[si]) / factor
                } else {
                    desired
                }
            } else {
                desired
            }
            .clamp(COL_DRAG_MIN_W[si], COL_DRAG_MAX_W[si])
            .round();
            if (w - self.settings.col_widths[si]).abs() >= 0.5 {
                self.settings.col_widths[si] = w;
            }
            return;
        }
        if self.settings.formula_col_width <= 0.0 {
            // 固化当前显示宽：公式剩余宽 + 压缩中的固定列宽，
            // 固化瞬间画面不变，此后拖动只改目标列。
            let widths = self.eff_table_widths();
            let eff = self.eff_col_widths();
            for i in [0usize, 1, 3, 4, 5] {
                self.settings.col_widths[i] = eff[i].round();
            }
            if self.settings.location_col_width <= 0.0 && widths[2] > 0.0 {
                self.settings.location_col_width = widths[2].round();
            }
            self.settings.formula_col_width = widths[3].round();
        }
        match pos {
            3 => self.settings.formula_col_width = desired,
            4 => self.settings.count_col_width = desired,
            5 => self.settings.col_widths[3] = desired,
            6 => self.settings.col_widths[4] = desired,
            7 => self.settings.col_widths[5] = desired,
            8 => self.settings.source_col_width = desired,
            9 => self.settings.status_col_width = desired,
            _ => self.settings.note_col_width = desired,
        }
    }

    // ---------- beta.7 Excel 式下拉填充 ----------
    /// 填充种子行（按行序升序）：Shift 选的第二种子优先
    /// （两行种子），否则单种子复制。递增语义在 core：仅
    /// 部位/名称/备注文本列两行种子数字递增，公式/件数/单位
    /// 原样循环复制绝不递增（改量必须人工改公式），故不做
    /// 「选中格+上一行」自动种子，避免件数被交替复制。
    fn fill_seed_rows(&self) -> Option<(u8, Vec<usize>)> {
        let (sel_row, pos) = self.cell_sel?;
        fill_column_of(pos)?;
        let row_ok = |i: usize| {
            self.doc
                .rows
                .get(i)
                .map(|r| r.kind == RowKind::Item)
                .unwrap_or(false)
        };
        if !row_ok(sel_row) {
            return None;
        }
        if let Some(seed2) = self.cell_seed2.filter(|&i| i != sel_row && row_ok(i)) {
            let mut rows = vec![sel_row, seed2];
            rows.sort_unstable();
            return Some((pos, rows));
        }
        Some((pos, vec![sel_row]))
    }

    /// 填充目标行：末种子行之后按当前可见行序向下 count 行
    /// （筛选/只看本分部时不填隐藏行；可见缓存无种子行时退到
    /// 文档行序）。分部/锁定行占位但不写入（见 apply_fill）。
    fn fill_target_rows(&self, seed_rows: &[usize], count: usize) -> Vec<usize> {
        let last = *seed_rows.iter().max().unwrap_or(&0);
        let visible = self.table_visible_cache.borrow();
        if let Some(p) = visible.iter().position(|&i| i == last) {
            return visible.iter().skip(p + 1).take(count).copied().collect();
        }
        drop(visible);
        (last + 1..self.doc.rows.len()).take(count).collect()
    }

    /// 填充柄拖拽位移 → 目标行数（行高口径与渲染一致，选中
    /// 行略高忽略；上限为末种子行后可见行数）。
    fn fill_count_for_dy(&self, dy: f64) -> usize {
        if dy <= 0.0 {
            return 0;
        }
        let Some((_, seed_rows)) = self.fill_seed_rows() else {
            return 0;
        };
        let row_h = self.settings.row_height.clamp(MIN_ROW_H, MAX_ROW_H);
        let want = (dy / row_h).round() as usize;
        let avail = self.fill_target_rows(&seed_rows, usize::MAX).len();
        want.min(avail)
    }

    /// 松手写入整批：core fill_values_for 按种子生成目标值
    /// （文本复制/数字递增/公式原样不调引用由 core 口径），
    /// 按目标位置对齐赋值——锁定/分部行跳过不写但占递增步
    /// 位，序列与行位置一致。整批一次 push_undo，Ctrl+Z 一
    /// 次撤销；只写白名单单列字段。
    fn apply_fill(&mut self, count: usize) {
        let Some((pos, seed_rows)) = self.fill_seed_rows() else {
            return;
        };
        let Some(column) = fill_column_of(pos) else {
            return;
        };
        let targets = self.fill_target_rows(&seed_rows, count);
        let writable = targets
            .iter()
            .filter(|&&i| {
                self.doc
                    .rows
                    .get(i)
                    .map(|r| r.kind == RowKind::Item && !r.locked)
                    .unwrap_or(false)
            })
            .count();
        if writable == 0 {
            self.status_text = format!(
                "填充未写入：目标 {} 行均为分部/锁定行（锁定行跳过不写）",
                targets.len()
            );
            return;
        }
        let seeds: Vec<String> = seed_rows
            .iter()
            .map(|&i| fill_cell_value(&self.doc.rows[i], pos))
            .collect();
        let mut values = fill_values_for(column, &seeds, targets.len());
        // core 返回长度兜底：不足以末值/种子复制补齐，超出截断
        if values.len() < targets.len() {
            let pad = values
                .last()
                .cloned()
                .unwrap_or_else(|| seeds.last().cloned().unwrap_or_default());
            values.resize(targets.len(), pad);
        }
        values.truncate(targets.len());
        self.push_undo();
        let mut written = 0usize;
        for (k, &idx) in targets.iter().enumerate() {
            let Some(row) = self.doc.rows.get_mut(idx) else {
                continue;
            };
            if row.kind != RowKind::Item || row.locked {
                continue;
            }
            fill_cell_write(row, pos, values[k].clone());
            written += 1;
        }
        self.is_dirty = true;
        self.recalc_cache();
        if let Some(sel) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
            self.load_row_into_draft(sel);
        }
        let skipped = targets.len() - written;
        self.status_text = format!(
            "已向下填充「{}」{} 行{}；Ctrl+Z 一次撤销整批{}",
            TABLE_COL_NAMES[pos as usize],
            written,
            if skipped > 0 {
                format!("（跳过分部/锁定 {skipped} 行）")
            } else {
                String::new()
            },
            if matches!(pos, 3 | 4 | 5) {
                "，目标行已回待核对"
            } else {
                ""
            }
        );
    }

    /// beta.31 C5 状态栏精简文本：只显示选中分部小计、错误数、
    /// 待核对数。选中分部 = 选中行所属的顶层（level 0）分组
    /// （选中分组本身亦然；无顶层分组时退到最近的父分组）；
    /// 小计取 evaluate_tree 的 group_totals（多单位并列显示，
    /// 不混加不同单位）。
    /// sub_bar 真实行高（与 view 固定 Pixel 行同口径）：供 tray
    /// 分隔条拖拽命中 top_end 计算，设置/模板为覆盖浮层不占此行。
    fn sub_bar_height(&self) -> f64 {
        if self.pending_unsaved.is_some() {
            64.0
        } else if self.show_new_proj_bar {
            104.0
        } else {
            0.0
        }
    }

    fn status_bar_text(&self) -> String {
        let d = self.doc.total_decimals;
        let (mut n_error, mut n_pending) = (0usize, 0usize);
        for (row, ev) in self.doc.rows.iter().zip(self.cached_evals.iter()) {
            if row.kind != RowKind::Item {
                continue;
            }
            if ev.subtotal.is_err() {
                n_error += 1;
            } else if row.effective_review_status(false) == ReviewStatus::Pending {
                n_pending += 1;
            }
        }
        let subtotal_txt = self
            .selected_row_idx
            .filter(|&i| i < self.doc.rows.len())
            .and_then(|sel| {
                let mut parent_group = None;
                for i in (0..=sel).rev() {
                    let r = &self.doc.rows[i];
                    if r.kind == RowKind::Group {
                        if r.level == 0 {
                            return Some(i);
                        }
                        if parent_group.is_none() {
                            parent_group = Some(i);
                        }
                    }
                }
                parent_group
            })
            .map(|gi| {
                let name = &self.doc.rows[gi].name;
                match self.cached_evals.get(gi) {
                    Some(ev) if !ev.group_totals.is_empty() => format!(
                        "选中分部小计：{name} {}",
                        ev.group_totals
                            .iter()
                            .map(|(u, v)| format!("{} {u}", fmt_qty(*v, d)))
                            .collect::<Vec<_>>()
                            .join(" | ")
                    ),
                    _ => format!("选中分部小计：{name} —"),
                }
            })
            .unwrap_or_else(|| "选中分部小计：—".into());
        // C5 精简口径保留，但操作提示（导入错误/层高确认等
        // status_text）须有可见出口：结果面板未打开时以短提示
        // 附在末尾（截断 60 字），不恢复旧长汇总串。
        let hint = if self.auto_result.is_none() && !self.status_text.trim().is_empty() {
            let t = status_hint_truncate(self.status_text.trim(), 40);
            format!("   |   {t}")
        } else {
            String::new()
        };
        format!("{subtotal_txt}   |   错误 {n_error}   |   待核对 {n_pending}{hint}")
    }

    /// beta.31 C5 自动算量说明进结果面板（状态栏已精简，不再
    /// 承载长说明）；status_text 同步保留供内部/日志口径一致。
    /// beta.33 生成前预览文本：图幅/层高/层数/已勾选构件/缺项，
    /// 只读汇总不改动工程；缺层高在此明示，确认后仍由生成逻辑拦截。
    /// beta.35 点是否在框选忽略区内（原始坐标）
    fn in_ignore_zone(&self, x: f64, y: f64) -> bool {
        self.ignore_zones
            .iter()
            .any(|z| x >= z.0 && x <= z.2 && y >= z.1 && y <= z.3)
    }

    /// beta.35 A8 当前选定图幅（或整图）GZ 标注按编号计数，
    /// 忽略区内不计。预览填写与生成共用口径。
    fn tie_column_groups_preview(&self) -> Vec<(String, usize)> {
        let Some((cad, _)) = self.scoped_cad() else {
            return Vec::new();
        };
        let texts: Vec<CadTextItem> = cad
            .text_items
            .iter()
            .filter(|t| !self.in_ignore_zone(t.x, t.y))
            .cloned()
            .collect();
        count_tie_column_labels(&texts, self.cad_scale_len())
            .into_iter()
            .map(|(code, list)| (code, list.len()))
            .collect()
    }

    fn auto_preview_text(&self, all: bool) -> String {
        let checked = self.geo_checked.iter().filter(|&&c| c).count();
        let mut lines = vec![if all {
            "计算全部平面图幅（逐幅生成一个分部）".to_string()
        } else {
            "自动算量（当前选定图幅）".to_string()
        }];
        if self.sheet_scopes.is_empty() {
            let (h, _) = self.whole_storey_height();
            lines.push(format!(
                "整图：层高 {h}m{}",
                if self.whole_storey_confirmed() {
                    "（已确认）"
                } else {
                    "（⚠未确认，生成将被拦截）"
                }
            ));
        } else {
            for (i, sc) in self.sheet_scopes.iter().enumerate() {
                let kind = self
                    .sheet_kinds_cache
                    .get(i)
                    .copied()
                    .unwrap_or(SheetKind::Unknown);
                if kind == SheetKind::Excluded {
                    continue;
                }
                if !all && self.active_scope != Some(i) {
                    continue;
                }
                lines.push(format!(
                    "{}：楼栋{} 楼层{} 层高{} 层数{}",
                    sc.name,
                    {
                        let b = self.scope_building(i);
                        if b.is_empty() {
                            "未识别".to_string()
                        } else {
                            b
                        }
                    },
                    {
                        let f = self.scope_floor_label(i);
                        if f.is_empty() {
                            "⚠未识别".to_string()
                        } else {
                            f
                        }
                    },
                    sc.storey_height_m
                        .map(|h| format!("{h}m"))
                        .unwrap_or_else(|| "⚠缺层高（该幅不生成）".into()),
                    sc.floor_count
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "1（默认）".into()),
                ));
            }
        }
        if all && !self.sheet_scopes.is_empty() {
            let plan: Vec<usize> = (0..self.sheet_scopes.len())
                .filter(|&i| {
                    self.sheet_kinds_cache
                        .get(i)
                        .copied()
                        .unwrap_or(SheetKind::Unknown)
                        == SheetKind::Plan
                })
                .collect();
            let (keep, dup) = self.plan_scope_dedup(&plan);
            if dup.is_empty() {
                lines.push(format!(
                    "去重：平面图幅 {} 幅无重复（同楼栋同楼层/同名拷贝判定），全部生成",
                    keep.len()
                ));
            } else {
                lines.push(format!(
                    "去重：平面图幅 {} 幅，重复组只选一幅生成 {} 幅，跳过 {} 幅（{}）",
                    plan.len(),
                    keep.len(),
                    dup.len(),
                    dup.iter()
                        .map(|(d, k)| format!(
                            "「{}」重复于「{}」跳过",
                            self.sheet_scopes[*d].name, self.sheet_scopes[*k].name
                        ))
                        .collect::<Vec<_>>()
                        .join("、")
                ));
            }
        }
        lines.push(format!(
            "几何识别已勾选构件 {checked} 条（共 {} 条）；门窗按规格樘、墙柱梁按 m³、抹灰 m² 单独分部",
            self.geo_candidates.len()
        ));
        let tie_groups = self.tie_column_groups_preview();
        if !tie_groups.is_empty() {
            lines.push(format!(
                "构造柱 GZ 标注 {} 处（{}）：下方按编号填截面宽/深/马牙槎总宽(mm)与柱高(m)，未填按墙厚×墙厚+马牙槎120/净高占位标待补；混凝土另行计量、与砌体重叠从砌体扣除",
                tie_groups.iter().map(|(_, n)| n).sum::<usize>(),
                tie_groups
                    .iter()
                    .map(|(c, n)| format!("{c}×{n}"))
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        // v1.3.0-beta.1 预览明示逐笔段人工状态：重新生成将按
        // 段ID回填人工扣减/逐段高度/确认/拆分，不静默丢失
        {
            let d_id = self.active_drawing_id();
            let scope_tag = if all {
                None
            } else {
                Some(
                    self.active_scope
                        .and_then(|i| self.sheet_scopes.get(i))
                        .map(|sc| scope_tag_for(sc))
                        .unwrap_or_default(),
                )
            };
            let segs: Vec<&WallSegmentRecord> = self
                .doc
                .rows
                .iter()
                .filter_map(|r| r.seg.as_ref())
                .filter(|sg| {
                    sg.drawing_id == d_id && scope_tag.as_deref().is_none_or(|t| sg.scope_tag == t)
                })
                .collect();
            if !segs.is_empty() {
                let manual_total: f64 = segs.iter().map(|sg| sg.manual_deduction_m3).sum();
                let confirmed_n = segs.iter().filter(|sg| sg.confirmed).count();
                let height_n = segs.iter().filter(|sg| sg.height_m.is_some()).count();
                let split_n = segs.iter().filter(|sg| !sg.split_parent.is_empty()).count();
                lines.push(format!(
                    "逐笔墙段：已有 {} 段记录，人工扣减合计 {manual_total:.4}m³（与自动扣减分开记账、防双扣）、已确认 {confirmed_n} 段、逐段高度 {height_n} 段、人工拆分叶段 {split_n} 段；重新生成按段ID回填保留",
                    segs.len()
                ));
            } else {
                lines.push(
                    "逐笔墙段：墙段将一段一行生成（W001…），点来源列在图上圈段，右栏「选中」页逐段确认/人工扣减/拆分"
                        .to_string(),
                );
            }
        }
        if !self.ignore_zones.is_empty() {
            lines.push(format!(
                "框选忽略区 {} 区：区内构件/GZ标注不识别不算量",
                self.ignore_zones.len()
            ));
        }
        lines.push(
            "确认后写入计算书（同图幅旧自动行将被替换，人工覆盖/锁定行保留）；取消不改动。".into(),
        );
        lines.push(format!(
            "砌筑净高=层高-梁高{}m（{}）；墙面抹灰高度{}；有房间时墙体抹灰只计一面防重复。门窗高度下方按类型+宽度分组填写，未填占位并标待补。",
            self.doc.parameter_value("梁高").unwrap_or(0.6),
            if self.doc.parameter_value("梁高").is_some() { "工程参数" } else { "默认粗估，请按结构图核对" },
            if self.plaster_include_beam_side { "含梁侧/按毛层高（设置开关）" } else { "按净高（与砌体一致）" }
        ));
        lines.join("\n")
    }

    fn show_auto_result(&mut self, text: String) {
        self.status_text = text.clone();
        self.auto_result = Some(text);
    }

    /// beta.31 C4 整体替换工程（新建空白/打开示例共用）：清图纸
    /// 工作态/识别结果/检查/差异/筛选，避免旧工程残留串到新工程
    /// （旧 ConfirmCreateProject 只清一部分，几何/平法结果靠
    /// scanned_for 不匹配被动隐藏）。调用方负责未保存拦截与撤销。
    fn replace_project_doc(&mut self, doc: ProjectDoc, status: String) {
        self.doc = doc;
        self.current_file = None;
        self.focus_group_idx = None;
        self.focus_only = false;
        self.active_drawing_idx = None;
        self.cad_doc = None;
        self.cad_highlight_layer = None;
        self.cad_highlight_segment = None;
        self.seg_edit_key = None;
        self.cad_focus_bounds = None;
        self.cad_selected_region = None;
        self.cad_pending = None;
        self.cad_measure_first = None;
        self.cad_excluded_blocks.clear();
        self.cad_uncertain_cache.clear();
        self.cad_block_counts_cache.clear();
        self.cad_unclaimed_cache.clear();
        self.geo_candidates.clear();
        self.geo_checked.clear();
        self.geo_scanned_for = None;
        self.geo_selected = None;
        self.rebar_annotations.clear();
        self.rebar_checked.clear();
        self.rebar_scanned_for = None;
        self.rebar_selected = None;
        self.layer_assignments.clear();
        self.show_layer_assign = false;
        self.scan_pdf_notice = None;
        self.calib_active = false;
        self.calib_first = None;
        self.calib_raw_dist = None;
        self.cad_poly_pts.clear();
        self.whole_storey_confirmed_m = None;
        self.storey_prefill_note.clear();
        self.storey_prefilled_heights.clear();
        self.check_issues.clear();
        self.check_ran = false;
        self.diff_report.clear();
        self.diff_held.clear();
        self.row_search.clear();
        self.row_status_filter = RowStatusFilter::All;
        self.table_page = 0;
        self.summary_page = 0;
        self.auto_result = None;
        self.show_new_proj_bar = false;
        self.restore_sheet_scopes_from_doc();
        self.refresh_param_drafts();
        self.selected_row_idx = if self.doc.rows.is_empty() {
            None
        } else {
            Some(0)
        };
        self.draft = DraftRow::default();
        self.recalc_cache();
        if let Some(i) = self.selected_row_idx {
            self.load_row_into_draft(i);
        }
        self.tab = WorkspaceTab::TreeTable;
        self.is_dirty = true;
        self.status_text = status;
    }

    /// 画布显示尺寸 effective（beta.37 宽高都填满）：宽按画布
    /// 列份额填满（宽屏 1.9:1、窄屏 2.3:1，扣列间距 6 与卡
    /// 内衬 12；cad_canvas_w 非 0 为用户上限档位），高按客户区
    /// 高扣顶栏/步骤工具栏/状态栏/边距约 176 DIP 填满剩余行高
    /// （展开帮助/诊断/扫描提示/校准/新建条时相应加扣）。旧版
    /// 高固定 = 宽*0.625 且高度预算扣 250，左右填满但上下留
    /// 大片黑边。渲染逻辑宽恒 960、逻辑高随显示宽高比变化
    /// （cad_logical_h），指针反算/拖拽/滚轮/渲染共用同一口径，
    /// 图纸等比不变形，只是视口上下多露图纸。
    /// 图纸页左步骤/图幅栏宽（第3批布局：左步骤图幅、
    /// 中画布、右墙段卡），画布宽计算与布局共用。
    fn cad_left_rail_w(&self) -> f64 {
        if self.is_narrow() { 196.0 } else { 232.0 }
    }

    fn eff_canvas_size(&self) -> (f64, f64) {
        let ratio = if self.is_narrow() {
            2.3 / 3.3
        } else {
            1.9 / 2.9
        };
        // 第3批：扣除左步骤栏与两道列间距，余宽按画布:右栏分
        let avail = self.eff_center_w() - self.cad_left_rail_w() - 12.0;
        let mut w = avail * ratio - 12.0;
        if self.cad_canvas_w > 0.0 {
            w = w.min(self.cad_canvas_w);
        }
        let w = w.max(380.0);
        let h = if self.client_size_dip.1 > 0.0 {
            // 工具区已移左栏，顶部只剩条件横幅，储备相应减小
            let mut reserve = 124.0;
            if self.cad_help_expanded {
                reserve += 96.0;
            }
            if self.diag_expanded {
                reserve += 72.0;
            }
            if self.scan_pdf_notice.is_some() {
                reserve += 36.0;
            }
            if self.calib_active {
                reserve += 40.0;
            }
            if self.pending_unsaved.is_some() {
                reserve += 70.0;
            } else if self.show_new_proj_bar {
                reserve += 110.0;
            } else if self.show_new_menu || self.show_open_menu {
                reserve += 54.0;
            }
            (self.client_size_dip.1 - reserve).max(300.0)
        } else {
            w * 0.625
        };
        (w, h)
    }

    fn eff_canvas_w(&self) -> f64 {
        self.eff_canvas_size().0
    }

    /// 渲染逻辑高：逻辑宽恒 960，逻辑高 = 960*显示高/显示宽，
    /// 与显示宽高比一致，位图等比缩放不变形。
    fn cad_logical_h(&self) -> u32 {
        let (w, h) = self.eff_canvas_size();
        (960.0 * h / w).round().clamp(360.0, 1200.0) as u32
    }

    fn cad_render_options(&self) -> CadRenderOptions {
        self.cad_render_options_ex(true)
    }
    /// beta.26 轻量 options：滚轮/悬停/吸附/拾取只需变换参数，
    /// 不构建 markers、不算未认领标红（真图每帧数十 ms 来源）
    fn cad_render_options_light(&self) -> CadRenderOptions {
        self.cad_render_options_ex(false)
    }
    fn cad_render_options_ex(&self, full: bool) -> CadRenderOptions {
        // 平法+几何画布标记共用 rebar_markers 通道（菱形+序号徽章）：
        // 平法在前、几何候选 center 在后，仅当扫描结果属于当前图纸时
        // 才画；定位选中/悬停下标按此偏移换算，locate 时互清对方选中。
        let active_id = self.active_drawing_id();
        let rebar_active = self.rebar_scanned_for.as_deref() == Some(active_id.as_str());
        let geo_active = self.geo_scanned_for.as_deref() == Some(active_id.as_str());
        let markers: Vec<(f64, f64, bool)> = if !full {
            Vec::new()
        } else {
            let mut markers: Vec<(f64, f64, bool)> = if rebar_active {
                self.rebar_annotations
                    .iter()
                    .enumerate()
                    .map(|(i, a)| {
                        (
                            a.x,
                            a.y,
                            self.rebar_checked.get(i).copied().unwrap_or(false),
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
            if geo_active {
                markers.extend(self.geo_candidates.iter().enumerate().map(
                    |(i, c): (usize, &GeoCandidate)| {
                        (
                            c.center.0,
                            c.center.1,
                            self.geo_checked.get(i).copied().unwrap_or(false),
                        )
                    },
                ));
            }
            markers
        };
        // 定位选中：几何选中按平法条数偏移；平法选中仅在平法结果
        // 属于当前图纸时传入（切图后旧下标不再误指几何标记）
        let rebar_selected = match self.geo_selected {
            Some(gi) if geo_active => {
                let rebar_n = if rebar_active {
                    self.rebar_annotations.len()
                } else {
                    0
                };
                Some(rebar_n + gi)
            }
            _ if rebar_active => self.rebar_selected,
            _ => None,
        };
        // 悬停标记：下标+坐标双校验，重扫/切图后旧悬停自动失效
        let rebar_hover = self.cad_hover_marker.and_then(|(i, x, y)| {
            markers.get(i).and_then(|&(mx, my, _)| {
                if (mx - x).abs() < 1e-6 && (my - y).abs() < 1e-6 {
                    Some(i)
                } else {
                    None
                }
            })
        });
        CadRenderOptions {
            zoom: self.cad_zoom,
            pan_x_frac: self.cad_pan_x,
            pan_y_frac: self.cad_pan_y,
            highlight_layer: self.cad_highlight_layer.clone(),
            focus_bounds: self.cad_focus_bounds.or_else(|| {
                self.active_scope
                    .and_then(|i| self.sheet_scopes.get(i))
                    .map(|sc| sc.bounds)
            }),
            selected_region: self.cad_selected_region.clone(),
            // 悬停环（cad 层 hover_region）：app 指针移动节流拾取后传入，
            // 徽章类别色+琥珀框；与 selected 独立，不覆盖用户选中。
            hover_region: self
                .cad_hover_region
                .as_ref()
                .map(|(l, i, _)| (l.clone(), *i)),
            // beta.28 编号徽章开关同步闭合环：关=只画选中+悬停，
            // 开=Auto（环数 >100 聚合、<=100 全画）
            badge_mode: if self.show_all_marker_badges {
                BadgeMode::Auto
            } else {
                BadgeMode::SelectedAndHover
            },
            show_region_badges: true,
            category_filter: self.cad_category_filter,
            fast_preview: self.cad_drag.map(|d| d.4).unwrap_or(false),
            rebar_markers: markers,
            // beta.12 描长/描面积/校准叠加标记：顶点+连线画在底图之上
            manual_points: {
                let mut pts = self.cad_poly_pts.clone();
                if let Some(a) = self.cad_measure_first.or(self.calib_first) {
                    pts.push(a);
                }
                pts
            },
            manual_closed: self.cad_tool == CadTool::MeasurePolygon && self.cad_poly_pts.len() >= 3,
            review_coloring: self.review_coloring,
            // 复核标红：当前图纸已几何扫描时，未被墙候选认领的墙线标红
            unclaimed_prims: if full && self.review_coloring && geo_active {
                self.cad_unclaimed_cache.clone()
            } else {
                HashSet::new()
            },
            scope_bounds: self
                .active_scope
                .and_then(|i| self.sheet_scopes.get(i))
                .map(|sc| sc.bounds),
            rebar_selected,
            rebar_hover,
            show_all_marker_badges: self.show_all_marker_badges,
            // v1.3.0-beta.1 逐笔段高亮：仅当段属当前图纸时画
            // （切图不串段、切回恢复；平移/缩放/切图幅保持同一段）
            highlight_segments: match &self.cad_highlight_segment {
                Some(seg)
                    if seg.has_geometry()
                        && (seg.drawing_id.is_empty() || seg.drawing_id == active_id) =>
                {
                    vec![HighlightSegment {
                        a: seg.a.unwrap(),
                        b: seg.b.unwrap(),
                        label: seg_canvas_label_qty(
                            seg,
                            self.doc
                                .rows
                                .iter()
                                .position(|r| {
                                    r.seg.as_ref().map(|sg| sg.id.as_str()) == Some(seg.id.as_str())
                                })
                                .and_then(|i| self.cached_evals.get(i))
                                .and_then(|e| e.expr_value.clone().ok()),
                        ),
                    }]
                }
                _ => Vec::new(),
            },
        }
    }

    /// beta.28 指针世界坐标附近最近的几何/平法标记（rebar_markers
    /// 通道下标+世界坐标）：只查属于当前图纸的扫描结果，容差为
    /// 世界坐标距离（调用方按屏幕像素/缩放换算）；无则 None。
    fn nearest_marker(&self, wx: f64, wy: f64, tol_world: f64) -> Option<(usize, f64, f64)> {
        let active_id = self.active_drawing_id();
        let mut best: Option<(f64, usize, f64, f64)> = None;
        let mut consider = |idx: usize, x: f64, y: f64| {
            let d2 = (x - wx).powi(2) + (y - wy).powi(2);
            if d2 <= tol_world * tol_world && best.map(|(bd, ..)| d2 < bd).unwrap_or(true) {
                best = Some((d2, idx, x, y));
            }
        };
        let mut offset = 0usize;
        if self.rebar_scanned_for.as_deref() == Some(active_id.as_str()) {
            for (i, a) in self.rebar_annotations.iter().enumerate() {
                consider(i, a.x, a.y);
            }
            offset = self.rebar_annotations.len();
        }
        if self.geo_scanned_for.as_deref() == Some(active_id.as_str()) {
            for (i, c) in self.geo_candidates.iter().enumerate() {
                consider(offset + i, c.center.0, c.center.1);
            }
        }
        best.map(|(_, idx, x, y)| (idx, x, y))
    }

    /// 切换图幅画布复位（第3批）：缩放 1、平移清零、清聚焦
    /// 范围后重画（聚焦为空时渲染按选定图幅 bounds 显示，
    /// 不出现沿用旧缩放/聚焦的空白画布）。
    fn reset_cad_view_scope_switch(&mut self) {
        self.cad_zoom = 1.0;
        self.cad_pan_x = 0.0;
        self.cad_pan_y = 0.0;
        self.cad_focus_bounds = None;
        self.pick_wall_cache = None;
        self.picked_wall = None;
        self.cad_view_changed();
        self.rerender_cad_preview();
    }

    /// 当前图幅层高（拾取墙段卡「用层高」）：分幅层高优先，
    /// 整图取工程参数/默认并标是否已确认（未确认明示核对，
    /// 不静默当确认值）。返回 (层高m, 说明)。
    fn pick_storey_height(&self) -> Option<(f64, String)> {
        if let Some(sc) = self.active_scope.and_then(|i| self.sheet_scopes.get(i)) {
            return sc
                .storey_height_m
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|h| (h, format!("图幅「{}」层高", sc.name)));
        }
        let (h, from_param) = self.whole_storey_height();
        if h.is_finite() && h > 0.0 {
            Some((
                h,
                if self.whole_storey_confirmed() {
                    "整图层高（已确认）".into()
                } else if from_param {
                    "工程参数层高（未确认，请核对）".into()
                } else {
                    "默认层高（未确认，请核对）".into()
                },
            ))
        } else {
            None
        }
    }

    /// 拾取墙网缓存签名：图纸/图幅/勾选/指认/忽略区/比例
    /// 任一变化即重算，保证拾取分段与自动算量同口径。
    fn pick_wall_cache_key(&self) -> String {
        let scope_part = match self.active_scope.and_then(|i| self.sheet_scopes.get(i)) {
            Some(sc) => scope_tag_for(sc),
            None => String::new(),
        };
        let checked_hash = self
            .geo_checked
            .iter()
            .fold(0u64, |acc, &c| acc.wrapping_mul(31) + u64::from(c));
        let assign_part = self
            .effective_assignments()
            .iter()
            .filter(|a| a.confirmed)
            .map(|a| format!("{}:{:?}", a.name, a.kind))
            .collect::<Vec<_>>()
            .join(";");
        format!(
            "{}|{}|{}|{}|{:x}|{}|{}",
            self.active_drawing_id(),
            scope_part,
            self.geo_candidates.len(),
            self.geo_checked.len(),
            checked_hash,
            assign_part,
            self.ignore_zones.len()
        )
    }

    /// 确保拾取墙网缓存就绪（第3批首次点击自动算）：未几何
    /// 识别时先自动识别（默认勾选口径同自动算量），再用与
    /// 自动算量相同的候选筛选 + build_wall_network 算当前
    /// 图幅逐段墙网并缓存（段号一致，勿另造分段）。
    fn ensure_pick_wall_cache(&mut self) -> bool {
        if self.cad_doc.is_none() {
            return false;
        }
        let d_id = self.active_drawing_id();
        if self.geo_scanned_for.as_deref() != Some(d_id.as_str()) {
            self.scan_geometry();
        }
        let key = self.pick_wall_cache_key();
        if self.pick_wall_cache.as_ref().is_some_and(|c| c.key == key) {
            return true;
        }
        let Some((cad, scope)) = self.scoped_cad() else {
            return false;
        };
        let scale = self.cad_scale_len();
        let selected: Vec<GeoCandidate> = self
            .geo_candidates
            .iter()
            .zip(self.geo_checked.iter())
            .filter(|&(_, &c)| c)
            .map(|(c, _)| c.clone())
            .filter(|c| !self.in_ignore_zone(c.center.0, c.center.1))
            // 定位切幅等路径下旧扫描候选可能含幅外构件，只取本幅
            .filter(|c| {
                scope
                    .as_ref()
                    .is_none_or(|sc| sc.contains(c.center.0, c.center.1))
            })
            .collect();
        let walls_sel: Vec<GeoCandidate> = selected
            .iter()
            .filter(|c| c.kind == GeoKind::Wall)
            .cloned()
            .collect();
        let openings_sel: Vec<GeoCandidate> = selected
            .iter()
            .filter(|c| matches!(c.kind, GeoKind::Door | GeoKind::Window))
            .cloned()
            .collect();
        // 柱筛选同自动算量：GZ 附近柱改由构造柱行计量，不进墙柱重叠
        let tie_texts: Vec<CadTextItem> = cad
            .text_items
            .iter()
            .filter(|t| !self.in_ignore_zone(t.x, t.y))
            .cloned()
            .collect();
        let tie_labels = count_tie_column_labels(&tie_texts, scale);
        let tie_pts: Vec<(f64, f64)> = tie_labels
            .iter()
            .flat_map(|(_, list)| list.iter().map(|l| (l.x, l.y)))
            .collect();
        let tie_near_raw = if scale > 0.0 { 1.0 / scale } else { 0.0 };
        let columns_sel: Vec<GeoCandidate> = selected
            .iter()
            .filter(|c| c.kind == GeoKind::Column)
            .filter(|c| {
                tie_pts.iter().all(|(x, y)| {
                    (c.center.0 - x).abs() > tie_near_raw || (c.center.1 - y).abs() > tie_near_raw
                })
            })
            .cloned()
            .collect();
        let storey_h = scope
            .as_ref()
            .and_then(|sc| sc.storey_height_m)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or_else(|| self.whole_storey_height().0);
        let network = build_wall_network(&cad, &walls_sel, &openings_sel, &columns_sel, storey_h);
        let (scope_tag, scope_name) = match &scope {
            Some(sc) => (scope_tag_for(sc), sc.name.clone()),
            None => (String::new(), String::new()),
        };
        let segs: Vec<PickedWallSeg> = network
            .segments
            .iter()
            .map(|seg: &WallSegment| PickedWallSeg {
                record: WallSegmentRecord {
                    id: seg.id.clone(),
                    a: Some(seg.a),
                    b: Some(seg.b),
                    drawing_id: d_id.clone(),
                    scope_tag: scope_tag.clone(),
                    scope_name: scope_name.clone(),
                    layer: seg.layer.clone(),
                    length_m: seg.length_m,
                    thickness_m: seg.thickness_m,
                    flags: seg.flags.clone(),
                    material_label: match seg.material_class {
                        WallMaterialClass::Masonry => "砌体".into(),
                        WallMaterialClass::ShearWall => "混凝土剪力墙".into(),
                        WallMaterialClass::ConcreteWall => "混凝土墙".into(),
                        WallMaterialClass::Unassigned => "材质待核对".into(),
                    },
                    material_basis: seg.material_basis.clone(),
                    exclusion_reason: seg.exclusion_reason.clone().unwrap_or_default(),
                    rule_version: "v1".into(),
                    ..Default::default()
                },
                opening_count: seg.openings.len(),
                opening_area_m2: seg.openings.iter().map(|o| o.width_m * o.height_m).sum(),
            })
            .collect();
        self.pick_wall_cache = Some(PickWallCache { key, segs });
        true
    }

    /// 确认拾取墙段（第3批）：生成长×高×厚一行；该段已在
    /// 表中（段 ID 或几何快照匹配）直接定位那行，同段重复
    /// 行只保留一条（自动行优先，锁定/人工覆盖行不删并明示），
    /// 防重复计量。墙高/墙厚取右栏墙段卡人工填值。
    fn confirm_picked_wall(&mut self) {
        let Some(picked) = self.picked_wall.clone() else {
            self.status_text = "拾取墙段：先用「拾取」工具点一笔墙，再在右栏墙段卡确认".into();
            return;
        };
        let seg = &picked.record;
        // 已在表：定位那行 + 同段去重
        let matches: Vec<usize> = self
            .doc
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                r.unit == "m³" && r.seg.as_ref().is_some_and(|sg| same_wall_segment(sg, seg))
            })
            .map(|(i, _)| i)
            .collect();
        if !matches.is_empty() {
            let keep = matches
                .iter()
                .copied()
                .find(|&i| self.doc.rows[i].note.contains("[自动算量]"))
                .unwrap_or(matches[0]);
            let dupes: Vec<usize> = matches
                .iter()
                .copied()
                .filter(|&i| i != keep)
                .filter(|&i| !self.doc.rows[i].locked && !self.doc.rows[i].manual_override)
                .collect();
            let retained = matches.len() - 1 - dupes.len();
            if !dupes.is_empty() {
                self.push_undo();
                for &i in dupes.iter().rev() {
                    self.doc.rows.remove(i);
                }
                self.is_dirty = true;
                self.recalc_cache();
            }
            let keep_idx = keep - dupes.iter().filter(|&&i| i < keep).count();
            self.selected_row_idx = Some(keep_idx);
            self.load_row_into_draft(keep_idx);
            self.cad_highlight_segment = Some(seg.clone());
            self.cad_side_tab = CadSideTab::Selected;
            self.rerender_cad_preview();
            self.status_text = format!(
                "墙段{}已在计算表中，已定位到该行（未重复生成{}）{}",
                seg.id,
                if dupes.is_empty() {
                    String::new()
                } else {
                    format!("，同段重复行已删除{}行只保留一条", dupes.len())
                },
                if retained > 0 {
                    format!("；另有{retained}行同段锁定/人工覆盖未删，请人工处理防重复计量")
                } else {
                    String::new()
                }
            );
            return;
        }
        let height: f64 = match self.pick_wall_height_input.trim().parse() {
            Ok(h) if h > 0.0 && h <= 30.0 => h,
            _ => {
                self.status_text =
                    "拾取墙段：请在右栏墙段卡填墙高（m），或点「用层高」带入后再确认".into();
                return;
            }
        };
        let thickness_mm: f64 = match self.pick_wall_thickness_input.trim().parse() {
            Ok(t) if (30.0..=2000.0).contains(&t) => t,
            _ => {
                self.status_text =
                    "拾取墙段：请在右栏墙段卡填墙厚（mm），或点「用图示厚」带入后再确认".into();
                return;
            }
        };
        let thickness = thickness_mm / 1000.0;
        let d_id = self.active_drawing_id();
        self.push_undo();
        let label = format!("{} / {} / 墙段{}中心线长（拾取）", d_id, seg.layer, seg.id);
        let (meas, _) = self.upsert_measurement(
            &d_id,
            &seg.layer,
            MeasureKind::Length,
            seg.length_m,
            "m",
            label,
        );
        let (pos, lvl, spec) = self.target_insert_pos_and_level();
        let mat = if seg.material_label.is_empty() {
            "墙"
        } else {
            seg.material_label.as_str()
        };
        let fmt_num = |v: f64| {
            let s = format!("{v:.4}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        };
        let opening_note = if picked.opening_count > 0 {
            format!(
                "；本段挂载洞口{}个面积{:.3}m²，本行长×高×厚未扣洞口，请人工扣减或自动算量生成扣减行后删除本行防重复",
                picked.opening_count, picked.opening_area_m2
            )
        } else {
            String::new()
        };
        let mut row = CalcRow::item_from_measurement(
            lvl,
            spec,
            format!(
                "{} {}厚 {}墙 长{:.2}m（拾取）",
                seg.id,
                thickness_mm.round() as i64,
                mat,
                seg.length_m
            ),
            format!(
                "{}[墙段{}中心线长]*{}[逐段墙高]*{}[墙厚{}]",
                meas.id,
                seg.id,
                fmt_num(height),
                fmt_num(thickness),
                thickness_mm.round() as i64
            ),
            "m³",
            format!(
                "[拾取墙段] 来源图纸 {}{}；墙段{}逐笔行，来源绑定段ID {}，端点 ({:.1},{:.1})→({:.1},{:.1})（图纸坐标）/ 图层[{}]；中心线长 {:.3}m（自动带出）、墙高{}m（人工填）、墙厚{}mm（人工填，图示{}mm），公式长×高×厚按 m³ 结算；材质判定：{}（依据：{}）{}；待核对：本段未确认{}",
                d_id,
                if seg.scope_tag.is_empty() {
                    String::new()
                } else {
                    format!("〔{}〕", seg.scope_tag)
                },
                seg.id,
                seg.id,
                seg.a.map(|p| p.0).unwrap_or(0.0),
                seg.a.map(|p| p.1).unwrap_or(0.0),
                seg.b.map(|p| p.0).unwrap_or(0.0),
                seg.b.map(|p| p.1).unwrap_or(0.0),
                seg.layer,
                seg.length_m,
                fmt_num(height),
                thickness_mm.round() as i64,
                (seg.thickness_m * 1000.0).round() as i64,
                mat,
                if seg.material_basis.is_empty() {
                    "无后端依据，请核对"
                } else {
                    seg.material_basis.as_str()
                },
                if seg.exclusion_reason.is_empty() {
                    String::new()
                } else {
                    format!("；排除原因：{}（已按待核对计）", seg.exclusion_reason)
                },
                opening_note
            ),
            &meas,
        );
        row.source_label = Some(format!("墙段{}", seg.id));
        row.item_feature = format!(
            "{}厚墙逐段按体积 m³ 结算，段{}（拾取）",
            thickness_mm.round() as i64,
            seg.id
        );
        let mut record = seg.clone();
        record.height_m = Some(height);
        record.manual_thickness_m = if (thickness - seg.thickness_m).abs() > 0.0005 {
            Some(thickness)
        } else {
            None
        };
        record.updated_at = local_now_string();
        row.seg = Some(record);
        if !seg.scope_name.is_empty() {
            row.location = seg.scope_name.clone();
        }
        self.doc.rows.insert(pos, row);
        self.selected_row_idx = Some(pos);
        self.recalc_cache();
        self.load_row_into_draft(pos);
        self.is_dirty = true;
        self.cad_highlight_segment = Some(seg.clone());
        self.cad_side_tab = CadSideTab::Selected;
        self.rerender_cad_preview();
        self.status_text = format!(
            "已生成墙段{}一行：长{:.2}m×高{}m×厚{}mm={:.3}m³（待核对；同段自动算量生成时只保留一条，人工墙高/墙厚回填保留）",
            seg.id,
            seg.length_m,
            fmt_num(height),
            thickness_mm.round() as i64,
            seg.length_m * height * thickness
        );
    }

    /// 点击画布（显示坐标 DIP）：按当前工具拾取/测长/点选面积/图块排除，含吸附提示。
    /// 拖拽松手未超阈值时也走这里。
    fn pick_cad_at(&mut self, sx: f64, sy: f64) {
        let cv_w = self.eff_canvas_w();
        let px = sx / cv_w * 960.0;
        let py = sy / cv_w * 960.0;
        let opts = self.cad_render_options_light();
        let Some(cad) = self.cad_doc.clone() else {
            return;
        };
        let (wx, wy) = screen_to_world(&cad, 960, self.cad_logical_h(), &opts, px, py);
        let view = opts
            .focus_bounds
            .unwrap_or_else(|| cad.effective_view_bounds());
        let span = ((view.2 - view.0).max(view.3 - view.1)).max(1.0);
        let pick_tol = (span * 0.06 / self.cad_zoom.max(0.25)).max(1.0);
        let snap_tol = (span * 0.025 / self.cad_zoom.max(0.25)).max(1e-6);
        let snap = snap_point(&cad, wx, wy, snap_tol);
        self.cad_snap_text = match &snap {
            Some(sp) => format!(
                "吸附：{} [{}] ({:.1}, {:.1})",
                sp.kind.label(),
                sp.layer,
                sp.x,
                sp.y
            ),
            None => "吸附：无（容差内无端点/交点/圆心）".into(),
        };
        let (ex, ey) = snap.as_ref().map(|sp| (sp.x, sp.y)).unwrap_or((wx, wy));
        // 两点校准优先于测量工具：依次点已知实际距离的两端
        if self.calib_active {
            match self.calib_first.take() {
                None => {
                    self.calib_first = Some((ex, ey));
                    self.calib_raw_dist = None;
                    self.status_text = format!(
                        "两点校准：已取第 1 点 ({ex:.1}, {ey:.1})，{}；再点第 2 点（两点应为图纸上已知实际距离的两端）",
                        self.cad_snap_text
                    );
                }
                Some(a) => {
                    let raw = ((ex - a.0).powi(2) + (ey - a.1).powi(2)).sqrt();
                    self.calib_raw_dist = Some(raw);
                    self.status_text = format!(
                        "两点校准：两点图纸距离 {raw:.2} 单位。请在校准栏填两点实际距离（米）后点「应用校准」；填错可重新点两点"
                    );
                }
            }
            self.rerender_cad_preview();
            return;
        }
        let scale = self.cad_scale_len();
        let d_id = self.active_drawing_id();
        match self.cad_tool {
            CadTool::MeasureLength => match self.cad_measure_first.take() {
                None => {
                    self.cad_measure_first = Some((ex, ey));
                    self.rerender_cad_preview();
                    self.status_text = format!(
                        "测长：已取第 1 点 ({ex:.1}, {ey:.1})，{}；再点第 2 点",
                        self.cad_snap_text
                    );
                }
                Some(a) => {
                    let m = measure_distance(a, (ex, ey), scale);
                    let layer = snap
                        .as_ref()
                        .map(|sp| sp.layer.clone())
                        .unwrap_or_else(|| "手动测量".into());
                    self.cad_pending = Some(PendingMeasure {
                        layer: layer.clone(),
                        block_name: None,
                        kind: MeasureKind::Length,
                        value: m.meters,
                        unit: "m".into(),
                        label: format!("{d_id} / {layer} / 手动测长 {:.3}m", m.meters),
                        name: format!("手动测长({layer})"),
                    });
                    self.status_text = format!(
                        "测长完成：{:.3} m（Δx {:.3}m，Δy {:.3}m），{}。右侧「确认入表」写入计算书",
                        m.meters,
                        m.dx_raw * scale,
                        m.dy_raw * scale,
                        self.cad_snap_text
                    );
                }
            },
            CadTool::MeasureArea => match measure_closed_area_at(&cad, wx, wy) {
                Some(a) => {
                    self.cad_selected_region = Some((a.layer.clone(), a.region_index));
                    // 第3批：只亮选中闭合环，不再整图层高亮
                    self.cad_highlight_layer = None;
                    let no_txt = a.number.map(|n| format!("#{n}")).unwrap_or_default();
                    self.cad_pending = Some(PendingMeasure {
                        layer: a.layer.clone(),
                        block_name: None,
                        kind: MeasureKind::Area,
                        value: a.area_m2,
                        unit: "m²".into(),
                        label: format!("{d_id} / {} / 闭合{} / 面积", a.layer, no_txt),
                        name: format!("{}闭合面积({}{})", a.category.label(), a.layer, no_txt),
                    });
                    self.rerender_cad_preview();
                    self.status_text = format!(
                        "点选面积：{}闭合环 {}（图层 [{}]）面积 {:.3}m²，周长 {:.3}m。右侧「确认入表」写入计算书",
                        a.category.label(),
                        no_txt,
                        a.layer,
                        a.area_m2,
                        a.perimeter_m
                    );
                }
                None => {
                    self.status_text =
                        "未点中闭合区域：请点在闭合环内部（点选面积要求点在环内）".into();
                }
            },
            CadTool::MeasurePolygon => {
                self.cad_poly_pts.push((ex, ey));
                let n = self.cad_poly_pts.len();
                let area_txt = if n >= 3 {
                    format!(
                        "，当前闭合面积约 {:.3}m²",
                        polygon_area_m2(&self.cad_poly_pts, scale)
                    )
                } else {
                    String::new()
                };
                self.rerender_cad_preview();
                self.status_text = format!(
                    "描面积：已点 {n} 个顶点{area_txt}；继续点顶点，点工具栏「完成描面积」确认入待确认区（可撤销上一点/清空）"
                );
            }
            CadTool::BlockExclude => {
                let hits = block_indices_near(&cad, wx, wy, pick_tol);
                match hits.first() {
                    Some(&idx) => {
                        let inst = cad.block_instances.get(idx).cloned();
                        let now_excluded = if self.cad_excluded_blocks.contains(&idx) {
                            self.cad_excluded_blocks.remove(&idx);
                            false
                        } else {
                            self.cad_excluded_blocks.insert(idx);
                            true
                        };
                        self.refresh_cad_caches();
                        let (lname, bname) = inst.map(|b| (b.layer, b.name)).unwrap_or_default();
                        let cnt_txt = self
                            .cad_block_counts_cache
                            .iter()
                            .find(|b| b.layer == lname && b.name == bname)
                            .map(|b| {
                                format!(
                                    "图块 [{bname}] 有效计数 {}（总 {}，排除 {}）",
                                    b.count, b.total, b.excluded
                                )
                            })
                            .unwrap_or_default();
                        self.status_text = format!(
                            "{}图块实例 #{idx} [{lname}/{bname}]。{cnt_txt}，右侧「+计数入表」按有效计数入表",
                            if now_excluded {
                                "已排除"
                            } else {
                                "已恢复"
                            }
                        );
                    }
                    None => {
                        self.status_text = if cad.block_instances.is_empty() {
                            "当前图纸无图块实例位置（旧工程文件），不可点选排除；重新导入图纸可补齐"
                                .into()
                        } else {
                            "附近无图块实例：请点在图块插入点附近排除/恢复".into()
                        };
                    }
                }
            }
            CadTool::ScopeSelect => {
                self.status_text = "分幅框选：按住拖拽框住一幅平面，松手成框".into();
            }
            CadTool::IgnoreZone => {
                self.status_text = "框选忽略：拖拽框住索引图/表格区，区内不识别不算量".into();
            }
            CadTool::Pick => {
                // 1.3.0第3批 点一笔墙：首次点击自动算当前图幅
                // 逐段墙网并缓存（与自动算量同分段段号一致），
                // 点到中心线距离 ≤ 半墙厚+8px 命中只高亮一段；
                // 去掉闭合环回退和整图层高亮（量面积仍用
                // 「点选面积」工具点选闭合环）。
                if !self.ensure_pick_wall_cache() {
                    self.status_text = "拾取墙段：请先导入图纸".into();
                } else {
                    // 8px 换算世界单位：屏幕 8 DIP 两点反算世界距
                    let (wx8, wy8) = screen_to_world(
                        &cad,
                        960,
                        self.cad_logical_h(),
                        &opts,
                        (sx + 8.0) / cv_w * 960.0,
                        py,
                    );
                    let px8_m = ((wx8 - wx).powi(2) + (wy8 - wy).powi(2)).sqrt() * scale;
                    let segs = self
                        .pick_wall_cache
                        .as_ref()
                        .map(|c| c.segs.clone())
                        .unwrap_or_default();
                    let mut best: Option<(f64, PickedWallSeg)> = None;
                    for cand in segs {
                        let (Some(a), Some(b)) = (cand.record.a, cand.record.b) else {
                            continue;
                        };
                        let dist_m = point_segment_dist_raw((wx, wy), a, b) * scale;
                        let tol_m = cand.record.thickness_m / 2.0 + px8_m;
                        if dist_m <= tol_m && best.as_ref().is_none_or(|(bd, _)| dist_m < *bd) {
                            best = Some((dist_m, cand));
                        }
                    }
                    match best {
                        Some((dist_m, picked)) => {
                            let seg = picked.record.clone();
                            self.cad_highlight_segment = Some(seg.clone());
                            self.cad_highlight_layer = None;
                            self.cad_selected_region = None;
                            self.geo_selected = None;
                            self.cad_pending = None;
                            // 墙高/墙厚人工填：草稿留空待填，
                            // 「用层高」「用图示厚」按钮带入
                            self.pick_wall_height_input.clear();
                            self.pick_wall_thickness_input.clear();
                            self.picked_wall = Some(picked.clone());
                            self.cad_side_tab = CadSideTab::Selected;
                            self.rerender_cad_preview();
                            // 已在表提示（确认时定位那行不重复生成）
                            let in_table = self.doc.rows.iter().any(|r| {
                                r.unit == "m³"
                                    && r.seg.as_ref().is_some_and(|sg| same_wall_segment(sg, &seg))
                            });
                            self.status_text = format!(
                                "已拾取墙段{}「{}」长{:.2}m 图示厚{}mm（距中心线{:.0}mm，只高亮本段）{}；右栏墙段卡填墙高/墙厚后确认{}",
                                seg.id,
                                seg.material_label,
                                seg.length_m,
                                (seg.thickness_m * 1000.0).round() as i64,
                                dist_m * 1000.0,
                                if picked.opening_count > 0 {
                                    format!("，挂载洞口{}个", picked.opening_count)
                                } else {
                                    String::new()
                                },
                                if in_table {
                                    "（该段已在表中，确认将定位到那行）"
                                } else {
                                    "生成长×高×厚一行"
                                }
                            );
                        }
                        None => {
                            self.picked_wall = None;
                            self.cad_highlight_segment = None;
                            self.cad_highlight_layer = None;
                            self.cad_selected_region = None;
                            self.rerender_cad_preview();
                            self.status_text = if self
                                .pick_wall_cache
                                .as_ref()
                                .is_some_and(|c| c.segs.is_empty())
                            {
                                "未点中墙段：当前图幅墙网为空（墙候选未勾选或未识别到墙），请在几何识别列表勾选墙候选后重试".into()
                            } else {
                                format!(
                                    "未点中墙段：请点在墙中心线半墙厚+8px 内（拾取只选一笔墙，量面积请用「点选面积」工具）；{}",
                                    self.cad_snap_text
                                )
                            };
                        }
                    }
                }
            }
        }
    }

    /// 是否处于画布交互中（左键拖拽/中键平移/滚轮停稳等待）：
    /// 交互中只变换已有位图，绝不全量渲染、绝不换帧、绝不更新
    /// 悬停/吸附等状态文本（整树 diff 与文本跳变都是闪烁源）。
    fn cad_interacting(&self) -> bool {
        self.cad_drag.map(|d| d.4).unwrap_or(false)
            || self.cad_middle_drag.is_some()
            || self
                .cad_middle_active_until
                .map(|t| Instant::now() < t)
                .unwrap_or(false)
            || self
                .cad_zoom_settle_at
                .map(|t| Instant::now() < t)
                .unwrap_or(false)
    }

    /// 视图变化统一登记：版本号+1（在途渲染帧过期丢弃）+
    /// 记 pending（停稳/松手后单次补渲）。预览仿射由 view
    /// 现算，不在此维护增量变换状态。
    fn cad_view_changed(&mut self) {
        self.cad_view_version = self.cad_view_version.wrapping_add(1);
        self.cad_render_pending = true;
    }

    /// 视图变化并启动停稳计时（滚轮/键盘/按钮缩放平移共用）：
    /// 连续操作重置计时，停稳 CAD_SETTLE_MS 后才全量渲染换帧。
    fn cad_view_changed_settle(&mut self) {
        self.cad_view_changed();
        self.cad_zoom_settle_at = Some(Instant::now() + Duration::from_millis(CAD_SETTLE_MS));
    }

    /// 切图/导入/重导：旧帧快照失效（只作占位不仿射），
    /// 在途旧图渲染帧按版本过期丢弃。
    fn cad_invalidate_frame_view(&mut self) {
        self.cad_frame_view_valid = false;
        self.cad_frame_pending_open = None;
        self.cad_view_changed();
    }

    /// 当前逻辑视图快照 (960 空间 scale, 世界中心)，与帧快照
    /// 同口径，供预览仿射与渲染快照使用。
    fn cad_current_view(&self) -> Option<(f64, (f64, f64))> {
        let cad = self.cad_doc.as_ref()?;
        let opts = self.cad_render_options_light();
        Some(view_transform(cad, 960, self.cad_logical_h(), &opts))
    }

    /// 拖拽平移：显示坐标增量 -> pan 分数（内容跟随光标）。
    /// 左键/WinUI 中键/tray 中键三路共用此换算（旧版 tray 路径
    /// 用 dx/cv_w/zoom 近似，与位图偏移差 up to 79%，松手换帧
    /// 图像大幅跳回，是中键拖拽残余闪烁主因）。
    fn cad_drag_pan(&mut self, dx_dip: f64, dy_dip: f64) {
        if dx_dip != 0.0 || dy_dip != 0.0 {
            self.cad_view_changed();
        }
        let Some(cad) = &self.cad_doc else { return };
        let opts = self.cad_render_options_light();
        let (scale, _) = view_transform(cad, 960, self.cad_logical_h(), &opts);
        let base = opts
            .focus_bounds
            .unwrap_or_else(|| cad.effective_view_bounds());
        let span_x = (base.2 - base.0).max(1.0);
        let span_y = (base.3 - base.1).max(1.0);
        let cv_w = self.eff_canvas_w();
        let dx_px = dx_dip / cv_w * 960.0;
        let dy_px = dy_dip / cv_w * 960.0;
        if scale > 0.0 {
            self.cad_pan_x -= dx_px / (scale * span_x);
            self.cad_pan_y += dy_px / (scale * span_y);
        }
    }

    /// 定位到某闭合环：高亮图层 + 红色徽章 + 画布缩放至该环范围
    fn focus_cad_region(&mut self, layer: &str, region_index: usize) {
        if let Some(r) = self.cad_doc.as_ref().and_then(|c| {
            closed_region_refs(c)
                .into_iter()
                .find(|r| r.layer == layer && r.region_index == region_index)
        }) {
            let view = self
                .cad_doc
                .as_ref()
                .map(|c| c.effective_view_bounds())
                .unwrap_or(r.bounds);
            let min_span = ((view.2 - view.0).max(view.3 - view.1) * 0.12).max(1.0);
            self.cad_focus_bounds = Some(pad_bounds(r.bounds, 0.35, min_span));
            self.cad_selected_region = Some((layer.to_string(), region_index));
            self.cad_highlight_layer = Some(layer.to_string());
            self.cad_zoom = 1.0;
            self.cad_pan_x = 0.0;
            self.cad_pan_y = 0.0;
            self.cad_view_changed();
        }
    }

    fn focus_cad_layer(&mut self, layer: &str) {
        if let Some(b) = self.cad_doc.as_ref().and_then(|c| layer_bounds(c, layer)) {
            self.cad_focus_bounds = Some(pad_bounds(b, 0.08, 1.0));
            self.cad_highlight_layer = Some(layer.to_string());
            self.cad_zoom = 1.0;
            self.cad_pan_x = 0.0;
            self.cad_pan_y = 0.0;
            self.cad_view_changed();
        }
    }

    /// beta.26 残余闪烁治理后的全量渲染：
    /// - 交互中（拖拽/中键/滚轮停稳等待）绝不渲染，只变换位图；
    ///   请求记 pending，松手/停稳后单次补渲。
    /// - 后台线程渲染 1280x800 抗锯齿帧，UI 不阻塞；
    /// - 完成帧进双缓冲后槽 opacity=0 预解码，ImageOpened 后
    ///   才翻帧，解码期间前台旧帧（带精确仿射）继续显示，
    ///   不露底色、不清变换、不跳位。
    fn rerender_cad_preview(&mut self) {
        if self.cad_doc.is_none() {
            self.cad_render_pending = false;
            return;
        }
        if self.cad_interacting() || self.cad_render_inflight.is_some() {
            self.cad_render_pending = true;
            return;
        }
        let Some(cad) = self.cad_doc.clone() else {
            return;
        };
        self.cad_last_render = Some(Instant::now());
        self.cad_render_pending = false;
        self.cad_render_seq += 1;
        let seq = self.cad_render_seq;
        self.cad_render_inflight = Some(seq);
        self.cad_render_version = self.cad_view_version;
        self.cad_render_view = self.cad_current_view().unwrap_or((1.0, (0.0, 0.0)));
        let cache_dir = std::env::temp_dir().join("squirrel_qty_cad");
        let _ = std::fs::create_dir_all(&cache_dir);
        // 唯一文件名：不覆盖在途帧，也不撞 Image URI 缓存；
        // 完成后读入内存字节即删文件，显示走 EncodedImage。
        let out_png = cache_dir.join(format!("cad_preview_{seq}.png"));
        let mut opts = self.cad_render_options();
        // 停稳帧抗锯齿全开：与位图预览的平滑缩放观感接近，
        // 换帧不再锯齿/线宽跳变（旧版 fast_preview=true）。
        opts.fast_preview = false;
        let (cv_w, cv_h) = self.eff_canvas_size();
        let preview_h = (CAD_PREVIEW_W as f64 * cv_h / cv_w)
            .round()
            .clamp(480.0, 1600.0) as u32;
        let excluded = self.cad_excluded_blocks.clone();
        let show_markers = self.cad_tool == CadTool::BlockExclude;
        std::thread::spawn(move || {
            let r = render_cad_preview_png_with_blocks(
                &cad,
                &out_png,
                CAD_PREVIEW_W,
                preview_h,
                &opts,
                &excluded,
                show_markers,
            )
            .map(|_| out_png);
            if let Ok(mut g) = CAD_RENDER_RESULT.lock() {
                *g = Some((seq, r));
            }
        });
    }

    /// 后台渲染完成处理（DragPollTick 在应用本帧输入之后调用，
    /// 本帧滚轮/平移已登记版本，过期帧在此被识别丢弃，不会
    /// 先换帧再被输入拉走造成一帧跳变）：
    /// - 版本过期（渲染期间视图已变）或已被 pending 请求取代：
    ///   丢弃本帧不换帧，只按最新状态补渲一帧——停稳后单次换帧，
    ///   不出现中间帧闪现后又被下一帧替换的双闪。
    /// - 否则进后缓冲预解码，ImageOpened 后翻帧。
    fn poll_cad_render_result(&mut self) {
        let result = CAD_RENDER_RESULT.lock().ok().and_then(|mut g| g.take());
        let Some((seq, r)) = result else { return };
        if self.cad_render_inflight != Some(seq) {
            if let Ok(path) = r {
                let _ = std::fs::remove_file(path);
            }
            return; // 过期帧丢弃
        }
        self.cad_render_inflight = None;
        let stale = self.cad_render_version != self.cad_view_version;
        if stale || self.cad_render_pending {
            if let Ok(path) = r {
                let _ = std::fs::remove_file(path);
            }
            if self.cad_interacting() {
                self.cad_render_pending = true;
            } else {
                self.cad_render_pending = false;
                self.rerender_cad_preview();
            }
            return;
        }
        match r {
            Ok(path) => {
                let bytes = std::fs::read(&path).unwrap_or_default();
                let _ = std::fs::remove_file(&path);
                if bytes.is_empty() {
                    self.status_text = "图纸预览渲染失败（空帧），继续显示上一帧".into();
                    return;
                }
                let back = 1 - self.cad_frame_front;
                self.cad_frames[back] = Some(CadFrame {
                    seq,
                    bytes: std::sync::Arc::from(bytes.into_boxed_slice()),
                    view: self.cad_render_view,
                    staged_at: Instant::now(),
                });
                self.cad_frame_pending_open = Some(seq);
                // 首帧无前台可显示时直接翻帧（占位文字下无闪烁问题，
                // 且避免 opacity=0 帧在无前台时迟迟不触发 opened）
                if self.cad_frames[self.cad_frame_front].is_none() {
                    self.cad_frame_front = back;
                    self.cad_frame_pending_open = None;
                    self.cad_frame_view_valid = true;
                }
            }
            Err(e) => {
                // 渲染失败保留旧帧与预览变换，不清变换跳回
                self.status_text = e;
            }
        }
    }

    /// 双缓冲翻帧（ImageOpened / 超时兜底共用）：后帧已解码，
    /// 只翻 opacity 前后台，几何由仿射现算恒对齐。
    fn promote_cad_frame(&mut self, seq: u64) {
        let back = 1 - self.cad_frame_front;
        if self.cad_frame_pending_open == Some(seq)
            && self.cad_frames[back].as_ref().map(|f| f.seq) == Some(seq)
        {
            self.cad_frame_front = back;
            self.cad_frame_pending_open = None;
            self.cad_frame_view_valid = true;
        }
    }

    /// 滚轮缩放：以光标（画布内最近指针位置，过期则画布中心）为中心，
    /// 缩放前后光标下世界点不变（精准定位）。
    /// delta + 光标客户区 DIP 坐标（钩子带来）；换算为画布内坐标后
    /// 以光标为中心缩放（评审 beta.17：不再丢弃 _cx/_cy）
    fn cad_wheel_zoom(&mut self, delta: i32, cx: f64, cy: f64) {
        if delta == 0 {
            return;
        }
        // 单帧 delta 封顶：快速滚动累积 delta 过大时一帧跳数倍，
        // 视觉上像无限放大；封顶 3 格/帧，连续滚动仍顺滑。
        let delta = delta.clamp(-360, 360);
        // 到限停止：已在上限继续放大/下限继续缩小直接返回，不重置
        // 停稳计时、不变换预览、不触发补渲。
        if (delta > 0 && self.cad_zoom >= CAD_ZOOM_MAX)
            || (delta < 0 && self.cad_zoom <= CAD_ZOOM_MIN)
        {
            return;
        }
        let factor = 1.0015f64.powi(delta); // 每格120 -> 约1.20倍
        let (cv_w, cv_h) = self.eff_canvas_size();
        let (sx, sy) = match self.cad_canvas_origin {
            Some((ox, oy)) => ((cx - ox).clamp(0.0, cv_w), (cy - oy).clamp(0.0, cv_h)),
            None => match self.cad_hover {
                Some((x, y, t)) if t.elapsed() < Duration::from_secs(3) => (x, y),
                _ => (cv_w * 0.5, cv_h * 0.5),
            },
        };
        let px = sx / cv_w * 960.0;
        let py = sy / cv_w * 960.0;
        // beta.26 滚轮零拷贝：借用算标量后释放，不再每帧深拷贝整图
        let (wx, wy, base) = {
            let Some(cad) = self.cad_doc.as_ref() else {
                return;
            };
            let opts = self.cad_render_options_light();
            let w = screen_to_world(cad, 960, self.cad_logical_h(), &opts, px, py);
            let base = opts
                .focus_bounds
                .unwrap_or_else(|| cad.effective_view_bounds());
            (w.0, w.1, base)
        };
        self.cad_zoom = (self.cad_zoom * factor).clamp(CAD_ZOOM_MIN, CAD_ZOOM_MAX);
        // 反算 pan 使 (wx,wy) 仍落在光标像素处
        let scale = {
            let Some(cad) = self.cad_doc.as_ref() else {
                return;
            };
            let opts2 = self.cad_render_options_light();
            view_transform(cad, 960, self.cad_logical_h(), &opts2).0
        };
        let span_x = (base.2 - base.0).max(1.0);
        let span_y = (base.3 - base.1).max(1.0);
        if scale > 0.0 {
            let cx_needed = wx - (px - 480.0) / scale;
            let cy_needed = wy + (py - self.cad_logical_h() as f64 * 0.5) / scale;
            self.cad_pan_x = (cx_needed - (base.0 + base.2) * 0.5) / span_x;
            self.cad_pan_y = (cy_needed - (base.1 + base.3) * 0.5) / span_y;
        }
        // 缩放中只变换已有位图：仿射由帧快照与逻辑视图现算，
        // 光标移动/连续滚动都不跳；停稳300ms单次全量渲染换帧。
        // 缩放中不逐帧改状态栏文本（减少整树 diff）。
        self.cad_view_changed_settle();
    }

    /// 画布快捷键动作（钩子截获与画布焦点两路共用）

    fn apply_cad_key(&mut self, action: CadKeyAction) {
        match action {
            CadKeyAction::ZoomIn => {
                self.cad_zoom = (self.cad_zoom * 1.3).clamp(CAD_ZOOM_MIN, CAD_ZOOM_MAX)
            }
            CadKeyAction::ZoomOut => {
                self.cad_zoom = (self.cad_zoom / 1.3).clamp(CAD_ZOOM_MIN, CAD_ZOOM_MAX)
            }
            CadKeyAction::Reset => {
                self.cad_zoom = 1.0;
                self.cad_pan_x = 0.0;
                self.cad_pan_y = 0.0;
                self.cad_focus_bounds = None;
            }
            CadKeyAction::FitBody => {
                // 直接走适应逻辑（下方 settle 渲染与之重复无害）
                self.cad_fit_adapt();
                return;
            }
            CadKeyAction::PanLeft => self.cad_pan_x -= 0.12 / self.cad_zoom,
            CadKeyAction::PanRight => self.cad_pan_x += 0.12 / self.cad_zoom,
            CadKeyAction::PanUp => self.cad_pan_y += 0.12 / self.cad_zoom,
            CadKeyAction::PanDown => self.cad_pan_y -= 0.12 / self.cad_zoom,
            CadKeyAction::Cancel => {
                // Esc 取消当前工具：回拾取、清待确认/选中/测量中状态
                self.cad_tool = CadTool::Pick;
                self.cad_pending = None;
                self.cad_measure_first = None;
                self.cad_poly_pts.clear();
                self.cad_selected_region = None;
                self.geo_selected = None;
                self.rebar_selected = None;
                self.cad_hover_region = None;
                self.cad_hover_marker = None;
                self.cad_highlight_layer = None;
                self.picked_wall = None;
                self.cad_highlight_segment = None;
                self.cad_drag = None;
                self.cad_middle_drag = None;
                self.scope_drag_start = None;
                self.fx_expanded = false;
                self.status_text = "已取消当前工具（Esc），回到拾取".into();
            }
        }
        if matches!(action, CadKeyAction::Cancel) {
            self.cad_view_changed();
            self.rerender_cad_preview();
        } else {
            // 键盘缩放/平移与滚轮同路：只变换位图+停稳单次换帧
            // （旧版每键重复即全量渲染，连按时逐帧换帧闪烁）
            self.cad_view_changed_settle();
        }
    }

    /// 中键双击/F：适应窗口（主体范围）
    fn cad_fit_body(&mut self) {
        // beta.34 中键双击/F 同「适应」：墙柱外包+5%边距
        self.cad_fit_adapt();
    }

    /// 钢筋平法识别：扫描当前图纸文字标注（cad 层 parse_rebar_annotations），
    /// 结果存入状态供右侧列表勾选；无文字/无标注时状态栏明确提示。
    /// beta.13 诊断包文本：版本/工程/图纸导入诊断/日志尾部，一键导出供排障
    fn diagnostics_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "松鼠算量 songshu-qto 诊断包\n版本: {}\n操作系统: {}\n工程: {}（{} 行，{} 张图纸，{} 条量测）\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            self.doc.project_name,
            self.doc.rows.len(),
            self.doc.drawings.len(),
            self.doc.measurements.len(),
        ));
        for (i, d) in self.doc.drawings.iter().enumerate() {
            out.push_str(&format!(
                "\n[图纸 {}] {} 楼栋{} 楼层{} 专业{} 图号{} 版本{} sha:{}",
                i + 1,
                d.name,
                d.building,
                d.floor,
                d.discipline,
                d.sheet_no,
                d.revision,
                d.source_sha256
            ));
        }
        if let Some(cad) = &self.cad_doc {
            let g = &cad.diagnostics;
            out.push_str(&format!(
                "\n\n[当前图纸] {}\n图元 {} 闭合环 {} 图块 {} 文字 {} 不支持 {} 代理实体 {} 代理对象 {} 代理提取 {} 丢失类型 {:?}\n警告: {}\n底图: {}\n状态栏: {}",
                cad.display_name,
                g.geometry_count,
                g.closed_count,
                g.block_count,
                g.text_count,
                g.unsupported_count,
                g.proxy_entity_count,
                g.proxy_object_count,
                g.proxy_extracted_count,
                g.proxy_lost_types,
                g.proxy_warning.clone().unwrap_or_else(|| "无".into()),
                cad.underlay
                    .as_ref()
                    .map(|u| format!("{}x{}px", u.width_px, u.height_px))
                    .unwrap_or_else(|| "无".into()),
                self.status_text,
            ));
        }
        // beta.6 输入/钩子诊断（此前 input_diagnostics 未接
        // 入诊断包，真机拖拽/滚轮定位无数据）：LL 事件计数、
        // 窗口拖动次数/轮询抑制数都在此
        out.push_str(&format!("\n\n[输入诊断] {}\n", tray::input_diagnostics()));
        out.push_str("\n\n[日志尾部]\n");
        out.push_str(&read_log_tail(200));
        out
    }

    fn scan_rebar_annotations(&mut self) {
        let Some(cad) = &self.cad_doc else {
            self.status_text = "请先导入图纸，再进行钢筋平法识别".into();
            return;
        };
        let d_id = self.active_drawing_id();
        if cad.text_items.is_empty() {
            self.rebar_annotations.clear();
            self.rebar_checked.clear();
            self.rebar_expanded_groups.clear();
            self.rebar_group_visible.clear();
            self.rebar_expanded_groups.clear();
            self.rebar_group_visible.clear();
            self.rebar_scanned_for = Some(d_id);
            self.status_text = "钢筋平法识别：当前图纸无文字标注（text_items 为空），无法识别平法钢筋；若为天正图纸，请 LCZH 导出 T3/DXF 后重新导入".into();
            return;
        }
        let n_text = cad.text_items.len();
        let anns = parse_rebar_annotations(&cad.text_items);
        // 默认勾选纵筋/箍筋/构件截面，Other 类需人工判断默认不勾
        self.rebar_checked = anns
            .iter()
            .map(|a| !matches!(&a.kind, RebarKind::Other))
            .collect();
        let n = anns.len();
        let n_checked = self.rebar_checked.iter().filter(|&&c| c).count();
        self.rebar_annotations = anns;
        self.rebar_expanded_groups.clear();
        self.rebar_group_visible.clear();
        self.rebar_scanned_for = Some(d_id);
        self.status_text = if n == 0 {
            format!(
                "钢筋平法识别：扫描 {n_text} 条文字，未识别到平法钢筋标注（如 4Φ20、Φ8@200、KL1 300×600）；请确认导入的是结构图且文字未被代理对象吞掉"
            )
        } else {
            format!(
                "钢筋平法识别：扫描 {n_text} 条文字，识别 {n} 条标注（默认勾选 {n_checked} 条），请在右侧列表核对勾选后点「确认生成钢筋行」"
            )
        };
    }

    /// 按勾选的平法标注生成钢筋计算行：纵筋 根数×长度占位×单位重；
    /// 箍筋 按间距估根数（构件长度占位）；构件截面记录截面面积。
    /// 长度等占位必须人工确认；重复生成先清旧 [平法识别] 行
    /// （人工覆盖/锁定行保留，与按构件生成同一策略）。
    fn generate_rebar_rows(&mut self) {
        const MARK: &str = "[平法识别]";
        let d_id = self.active_drawing_id();
        if self.cad_doc.is_none() || self.rebar_scanned_for.as_deref() != Some(d_id.as_str()) {
            self.status_text =
                "钢筋平法识别：请先点「钢筋平法识别」扫描当前图纸，再确认生成".into();
            return;
        }
        let selected: Vec<RebarAnnotation> = self
            .rebar_annotations
            .iter()
            .zip(self.rebar_checked.iter())
            .filter(|&(_, &c)| c)
            .map(|(a, _)| a.clone())
            .collect();
        if selected.is_empty() {
            self.status_text =
                "钢筋平法识别：未勾选任何标注，未生成钢筋行（可在列表中勾选或点全选）".into();
            return;
        }
        self.push_undo();
        let retained_manual = self
            .doc
            .rows
            .iter()
            .filter(|r| r.note.contains(MARK) && r.requires_manual_confirm())
            .count();
        self.doc
            .rows
            .retain(|r| !r.note.contains(MARK) || r.requires_manual_confirm());
        let active_floor = self
            .active_drawing_idx
            .and_then(|i| self.doc.drawings.get(i))
            .map(|d| d.floor.trim().to_string())
            .unwrap_or_default();
        let mut rows: Vec<CalcRow> = Vec::new();
        let mut grp = CalcRow::group(0, Specialty::Rebar, "钢筋平法识别（自动生成）");
        grp.note = format!(
            "{MARK} 来源图纸 {d_id} 文字标注；长度/根数/箍筋单根长为占位，必须人工确认后修改公式，重复生成自动替换旧行"
        );
        rows.push(grp);
        for ann in &selected {
            let member = ann
                .member
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty());
            let prefix = member.map(|m| format!("{m} ")).unwrap_or_default();
            let dia = ann.diameter_mm.filter(|v| v.is_finite() && *v > 0.0);
            let dia_txt = dia
                .map(|d| format!("Φ{}", fmt_rebar_num(d)))
                .unwrap_or_else(|| "Φ?".into());
            // 无直径时以 Φ10 单位重占位并在备注标明，避免公式为 0 被误当已算
            let unit_weight = dia.map(rebar_unit_weight_kg_per_m).unwrap_or(0.617);
            let mut extra = String::new();
            if dia.is_none() && !matches!(&ann.kind, RebarKind::MemberSection) {
                extra.push_str("；直径未识别，单位重按 Φ10 占位请按实际改");
            }
            let (name, formula, unit) = match &ann.kind {
                RebarKind::Longitudinal => {
                    let count = ann.count.filter(|&c| c > 0);
                    if count.is_none() {
                        extra.push_str("；根数未识别按 1 根占位请按实际改");
                    }
                    (
                        format!("{prefix}纵筋 {dia_txt}（{}）", ann.raw),
                        format!(
                            "{}[根数]*1[单根长度m,请按实际改]*{unit_weight:.3}[{dia_txt}单位重kg/m]",
                            count.unwrap_or(1)
                        ),
                        "kg",
                    )
                }
                RebarKind::Stirrup => {
                    let spacing = ann
                        .spacing_mm
                        .map(|(dense, _)| dense)
                        .filter(|v| v.is_finite() && *v > 0.0);
                    if spacing.is_none() {
                        extra.push_str("；间距未识别按 200mm 占位请按实际改");
                    }
                    extra.push_str("；箍筋根数按构件长度/间距+1 估算，加密区未计请人工核对");
                    (
                        format!(
                            "{prefix}箍筋 {dia_txt}@{}（{}）",
                            fmt_rebar_num(spacing.unwrap_or(200.0)),
                            ann.raw
                        ),
                        format!(
                            "(1[构件长度m,请按实际改]*1000/{}[间距mm]+1[根数估算])*1[单根箍筋长度m,请按实际改]*{unit_weight:.3}[{dia_txt}单位重kg/m]",
                            fmt_rebar_num(spacing.unwrap_or(200.0))
                        ),
                        "kg",
                    )
                }
                RebarKind::MemberSection => match ann.section_mm {
                    Some((b, h)) => (
                        format!(
                            "{prefix}构件截面 {}×{}（{}）",
                            fmt_rebar_num(b),
                            fmt_rebar_num(h),
                            ann.raw
                        ),
                        format!(
                            "{}[截面宽mm]*{}[截面高mm]/1000000",
                            fmt_rebar_num(b),
                            fmt_rebar_num(h)
                        ),
                        "m²",
                    ),
                    None => {
                        extra.push_str("；截面尺寸未识别请按实际填写");
                        (
                            format!("{prefix}构件截面（{}）", ann.raw),
                            "0[截面待填,请按实际改]".into(),
                            "m²",
                        )
                    }
                },
                _ => {
                    extra.push_str("；未分类标注，公式请按实际填写");
                    (
                        format!("{prefix}钢筋标注（{}）", ann.raw),
                        "0[请按实际填写公式]".into(),
                        "kg",
                    )
                }
            };
            let spans_txt = ann
                .spans
                .map(|sp| format!("；跨数 {sp}"))
                .unwrap_or_default();
            let ann_note = if ann.note.trim().is_empty() {
                String::new()
            } else {
                format!("；识别备注：{}", ann.note.trim())
            };
            let mut row = CalcRow::item(
                1,
                Specialty::Rebar,
                "",
                name,
                formula,
                "1",
                unit,
                format!(
                    "{MARK} 来源图纸 {d_id} 文字标注「{}」图层[{}] 置信度{:.0}%{spans_txt}{ann_note}；长度需人工确认{extra}",
                    ann.raw,
                    ann.layer,
                    rebar_confidence_pct(ann.confidence)
                ),
            );
            row.source_label = Some(format!("{d_id} / 平法标注「{}」", ann.raw));
            row.floor = active_floor.clone();
            if row.location.trim().is_empty() {
                row.location = active_floor.clone();
            }
            rows.push(row);
        }
        let item_cnt = selected.len();
        let start = self.doc.rows.len();
        self.doc.rows.extend(rows);
        self.selected_row_idx = Some(start);
        self.tab = WorkspaceTab::TreeTable;
        self.recalc_cache();
        self.load_row_into_draft(start);
        self.status_text = format!(
            "已按平法识别生成钢筋行 {item_cnt} 项（旧 [平法识别] 行已替换{}）；公式中长度/根数为占位，请逐行人工确认修改",
            if retained_manual > 0 {
                format!("，{retained_manual} 条人工覆盖/锁定旧行保留待处理")
            } else {
                String::new()
            }
        );
    }

    /// beta.9 几何识别：扫描当前图纸几何候选（cad 层
    /// detect_geometry_candidates，凭形状识别墙/柱/门/窗，不依赖图层名），
    /// 结果存入状态供右侧列表勾选；默认勾选阈值基准 60%，按历史勾选
    /// 反馈（geo_feedback）逐类型微调（50%–75%），低置信需人工判断。
    /// 当前有效图层指认：界面清单优先，其次工程已存指认（跨图纸复用）。
    fn effective_assignments(&self) -> Vec<LayerAssignment> {
        if self.layer_assignments.iter().any(|a| a.confirmed) {
            return self.layer_assignments.clone();
        }
        self.doc
            .layer_assignments
            .iter()
            .map(|r| LayerAssignment {
                name: r.name.clone(),
                is_block: r.is_block,
                kind: AssignKind::from_label(&r.kind),
                confirmed: r.confirmed,
            })
            .collect()
    }

    /// beta.17 当前算量范围图纸：选定分幅时裁到该幅（识别/算量
    /// 只算选定范围），未选定时整图。返回 (图纸, 分幅说明)。
    fn scoped_cad(&self) -> Option<(CadDocument, Option<SheetScope>)> {
        self.scoped_cad_for(self.active_scope)
    }

    /// 指定分幅（None=整图）的算量范围图纸，批量逐幅生成用，
    /// 不改变当前选定分幅。
    fn scoped_cad_for(
        &self,
        scope_idx: Option<usize>,
    ) -> Option<(CadDocument, Option<SheetScope>)> {
        let cad = self.cad_doc.as_ref()?;
        match scope_idx.and_then(|i| self.sheet_scopes.get(i)) {
            Some(scope) => Some((filter_doc_to_scope(cad, scope), Some(scope.clone()))),
            None => Some((cad.clone(), None)),
        }
    }

    /// 几何候选默认勾选（扫描列表与批量逐幅生成共用同一口径）：
    /// 置信度阈值（反馈微调）或墙图层墙候选 ≥50%。
    fn default_geo_checked(&self, cands: &[GeoCandidate]) -> Vec<bool> {
        let mut checked: Vec<bool> = cands
            .iter()
            .map(|c: &GeoCandidate| {
                c.confidence >= self.geo_feedback.threshold(c.kind)
                    // beta.18：墙图层（WALL/墙，含天正复合图层名）上的
                    // 墙候选默认勾选，不被非常用墙厚/反馈阈值挡掉，
                    // 保证自动算量生成墙 m³ 行（仍可人工取消勾选）
                    || (c.kind == GeoKind::Wall
                        && classify_layer_category(&c.layer).is_wall()
                        && c.confidence >= 0.50)
            })
            .collect();
        // beta.34 A6 可疑图层：有明确墙层时其他图层墙候选默认不勾；
        // S- 结构参照墙默认待指认不勾（确认指认墙层除外）
        let confirmed_wall_layers: HashSet<String> = self
            .effective_assignments()
            .iter()
            .filter(|a| {
                a.confirmed
                    && !a.is_block
                    && matches!(a.kind, AssignKind::Wall | AssignKind::ConcreteWall)
            })
            .map(|a| a.name.clone())
            .collect();
        apply_suspicious_wall_defaults(cands, &mut checked, &confirmed_wall_layers);
        checked
    }

    /// beta.34 A6 可疑/结构参照墙计数（扫描状态与识别组标题明示）
    fn suspicious_wall_counts(&self, cands: &[GeoCandidate], checked: &[bool]) -> (usize, usize) {
        let mut susp = 0usize;
        let mut structural = 0usize;
        for (c, ck) in cands.iter().zip(checked.iter()) {
            if c.kind != GeoKind::Wall || *ck {
                continue;
            }
            if is_structural_reference_layer(&c.layer) {
                structural += 1;
            } else if is_suspicious_wall_layer(&c.layer)
                || !classify_layer_category(&c.layer).is_wall()
            {
                susp += 1;
            }
        }
        (susp, structural)
    }

    /// beta.34 A7 图幅楼栋：分幅名/幅内图名文字中的楼栋标识
    /// （1-1# 等）；多值冲突取首个图名式提及，无则空。
    fn compute_scope_building(&self, idx: usize) -> String {
        let Some(sc) = self.sheet_scopes.get(idx) else {
            return String::new();
        };
        if let Some(b) = building_tag_in_text(&sc.name) {
            return b;
        }
        if let Some(cad) = &self.cad_doc {
            for t in cad.text_items.iter().filter(|t| sc.contains(t.x, t.y)) {
                if t.text.contains("平面图") {
                    if let Some(b) = building_tag_in_text(&t.text) {
                        return b;
                    }
                }
            }
            // 图名无楼栋时退到幅内任意楼栋标识（标高表等不算：
            // 只认带平面/楼层字样的文字，防混表误归栋）
            for t in cad.text_items.iter().filter(|t| sc.contains(t.x, t.y)) {
                // 标高一览表题名（1-1#栋标高一览表）/独立楼栋号
                // 文字（1-1#）同为本幅楼栋证据（真图图名分两段）
                let txt = t.text.trim();
                if txt.contains("层") || txt.contains("标高") || txt.len() <= 8 {
                    if let Some(b) = building_tag_in_text(txt) {
                        return b;
                    }
                }
            }
        }
        // 图纸文件名楼栋（单栋文件时各幅同栋）
        self.active_drawing_idx
            .and_then(|i| self.doc.drawings.get(i))
            .and_then(|d| {
                building_tag_in_text(&d.name).or_else(|| {
                    let b = d.building.trim();
                    (!b.is_empty()).then(|| b.to_string())
                })
            })
            .unwrap_or_default()
    }

    /// beta.34 A7 图幅楼层标识（归一 label，如 6-12F）；未知空
    fn compute_scope_floor_label(&self, idx: usize) -> String {
        let (Some(cad), Some(sc)) = (&self.cad_doc, self.sheet_scopes.get(idx)) else {
            return String::new();
        };
        infer_scope_floor(cad, sc)
            .map(|(f, _)| f.label())
            .unwrap_or_else(|| sc.floor.trim().to_string())
    }

    fn scope_meta(&self) -> (Vec<String>, Vec<String>) {
        let key = format!(
            "{}|{}",
            self.active_drawing_id(),
            self.sheet_scopes
                .iter()
                .map(|sc| format!("{}:{}:{}", sc.name, sc.floor, sc.bounds.0 as i64))
                .collect::<Vec<_>>()
                .join(";")
        );
        {
            let cache = self.scope_meta_cache.borrow();
            if cache.0 == key && cache.1.len() == self.sheet_scopes.len() {
                return (cache.1.clone(), cache.2.clone());
            }
        }
        let buildings: Vec<String> = (0..self.sheet_scopes.len())
            .map(|i| self.compute_scope_building(i))
            .collect();
        let floors: Vec<String> = (0..self.sheet_scopes.len())
            .map(|i| self.compute_scope_floor_label(i))
            .collect();
        *self.scope_meta_cache.borrow_mut() = (key, buildings.clone(), floors.clone());
        (buildings, floors)
    }

    fn scope_building(&self, idx: usize) -> String {
        self.scope_meta().0.get(idx).cloned().unwrap_or_default()
    }

    fn scope_floor_label(&self, idx: usize) -> String {
        self.scope_meta().1.get(idx).cloned().unwrap_or_default()
    }

    /// beta.34 A7 平面图幅重复组：(保留幅下标集, 跳过幅→保留幅)
    fn plan_scope_dedup(&self, plan_indices: &[usize]) -> (Vec<usize>, Vec<(usize, usize)>) {
        let infos: Vec<SheetDedupInfo> = plan_indices
            .iter()
            .map(|&i| SheetDedupInfo {
                index: i,
                building: self.scope_building(i),
                floor: self.scope_floor_label(i),
                name: self.sheet_scopes[i].name.clone(),
            })
            .collect();
        let groups = duplicate_sheet_groups(&infos);
        let mut skipped: Vec<(usize, usize)> = Vec::new();
        for g in &groups {
            if let Some((&keep, rest)) = g.split_first() {
                for &dup in rest {
                    skipped.push((dup, keep));
                }
            }
        }
        let keep: Vec<usize> = plan_indices
            .iter()
            .copied()
            .filter(|i| !skipped.iter().any(|(d, _)| d == i))
            .collect();
        (keep, skipped)
    }

    /// beta.34 图幅是否已生成（计算书含该幅 scope_tag 自动行）
    fn scope_generated(&self, idx: usize) -> bool {
        let Some(sc) = self.sheet_scopes.get(idx) else {
            return false;
        };
        let tag = scope_tag_for(sc);
        let needle = format!("〔{tag}〕");
        self.doc.rows.iter().any(|r| {
            r.note.contains(&needle) || r.source_label.as_deref().is_some_and(|l| l.contains(&tag))
        })
    }

    /// beta.34 步骤失效：改动第 step 步（0起）后，后面已生成
    /// 结果标需重新生成；重新生成成功后清除（见生成入口）。
    fn mark_cad_stale_from(&mut self, step: usize) {
        let has_result = self.doc.rows.iter().any(|r| r.note.contains("[自动算量]"));
        if has_result {
            self.cad_stale_from = Some(match self.cad_stale_from {
                Some(old) => old.min(step + 1),
                None => step + 1,
            });
        }
    }

    /// beta.34 筛选按钮构件数：几何候选按类别计数（墙147/门窗83
    /// 口径），未扫描时退回闭合环/图块计数，不再显示线条数。
    fn cad_category_component_count(&self, cat: ComponentCategory) -> usize {
        let active_id = self.active_drawing_id();
        if self.geo_scanned_for.as_deref() == Some(active_id.as_str())
            && !self.geo_candidates.is_empty()
        {
            return self
                .geo_candidates
                .iter()
                .filter(|c| match cat {
                    ComponentCategory::Wall => c.kind == GeoKind::Wall && !c.is_concrete_wall,
                    ComponentCategory::ConcreteWall => {
                        c.kind == GeoKind::Wall && c.is_concrete_wall
                    }
                    ComponentCategory::Column => c.kind == GeoKind::Column,
                    ComponentCategory::DoorWindow => {
                        matches!(c.kind, GeoKind::Door | GeoKind::Window)
                    }
                    _ => false,
                })
                .count();
        }
        // 未扫描：闭合环+图块件数（构件口径），轴线/标注/梁无构件数记 0
        match &self.cad_doc {
            Some(cad) => cad
                .layers
                .iter()
                .filter(|(lname, stat)| stat.visible && classify_layer_category(lname) == cat)
                .map(|(_, stat)| {
                    stat.closed_regions.len() + stat.block_counts.values().sum::<usize>()
                })
                .sum(),
            None => 0,
        }
    }

    /// beta.34「适应」：按墙和柱外包范围留 5% 边距定位；
    /// 无候选时按墙/柱图层范围，再退回选定分幅/主体范围。
    fn cad_fit_adapt(&mut self) {
        let mut bounds: Option<(f64, f64, f64, f64)> = None;
        fn grow(bounds: &mut Option<(f64, f64, f64, f64)>, b: (f64, f64, f64, f64)) {
            *bounds = Some(match *bounds {
                None => b,
                Some(o) => (o.0.min(b.0), o.1.min(b.1), o.2.max(b.2), o.3.max(b.3)),
            });
        }
        let active_id = self.active_drawing_id();
        if self.geo_scanned_for.as_deref() == Some(active_id.as_str()) {
            for c in self
                .geo_candidates
                .iter()
                .filter(|c| matches!(c.kind, GeoKind::Wall | GeoKind::Column))
            {
                // 只算当前分幅内的墙柱（整图时全算）
                if let Some(sc) = self.active_scope.and_then(|i| self.sheet_scopes.get(i)) {
                    if !sc.contains(c.center.0, c.center.1) {
                        continue;
                    }
                }
                grow(&mut bounds, c.bounds);
            }
        }
        if bounds.is_none() {
            if let Some(cad) = &self.cad_doc {
                for (lname, stat) in &cad.layers {
                    let cat = classify_layer_category(lname);
                    if stat.visible && (cat.is_wall() || cat == ComponentCategory::Column) {
                        if let Some(b) = layer_bounds(cad, lname) {
                            // 分幅内图层范围与分幅求交，防整图墙层撑爆单幅
                            let b = match self.active_scope.and_then(|i| self.sheet_scopes.get(i)) {
                                Some(sc) => (
                                    b.0.max(sc.bounds.0),
                                    b.1.max(sc.bounds.1),
                                    b.2.min(sc.bounds.2),
                                    b.3.min(sc.bounds.3),
                                ),
                                None => b,
                            };
                            if b.2 > b.0 && b.3 > b.1 {
                                grow(&mut bounds, b);
                            }
                        }
                    }
                }
            }
        }
        match bounds {
            Some(b) if b.2 > b.0 && b.3 > b.1 => {
                // pad_bounds frac 为每侧比例：0.05 = 留 5% 边距
                self.cad_focus_bounds = Some(pad_bounds(b, 0.05, 1.0));
                self.status_text =
                    "已适应：按墙和柱外包范围显示（留5%边距）；点「全图」看整幅图框".into();
            }
            _ => {
                self.cad_focus_bounds = self
                    .active_scope
                    .and_then(|i| self.sheet_scopes.get(i))
                    .map(|sc| sc.bounds);
                self.status_text =
                    "已适应：未识别墙柱，按选定图幅/主体范围显示；先几何识别后适应按墙柱外包"
                        .into();
            }
        }
        self.cad_zoom = 1.0;
        self.cad_pan_x = 0.0;
        self.cad_pan_y = 0.0;
        self.cad_view_changed();
        self.rerender_cad_preview();
    }

    fn scan_geometry(&mut self) {
        let d_id: String = self.active_drawing_id();
        let Some((cad_owned, scope)) = self.scoped_cad() else {
            self.status_text = "请先导入图纸，再进行几何识别".into();
            return;
        };
        // beta.16 图层指认：已确认指认时只在指认图层/图块配对识别；
        // 未指认时与普通几何识别一致（cad 层保证）
        let assignments: Vec<LayerAssignment> = self.effective_assignments();
        let cad = &cad_owned;
        let mut cands: Vec<GeoCandidate> = detect_geometry_candidates_assigned(cad, &assignments);
        // beta.35 框选忽略区内候选不识别（索引图/表格区）
        if !self.ignore_zones.is_empty() {
            cands.retain(|c| !self.in_ignore_zone(c.center.0, c.center.1));
        }
        // beta.10 按置信度降序，列表按高/中/低分组展示，真实图先核对高置信
        cands.sort_by(|a: &GeoCandidate, b: &GeoCandidate| {
            b.confidence
                .partial_cmp(&a.confidence)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        self.geo_checked = self.default_geo_checked(&cands);
        self.geo_feedback_marks = vec![None; cands.len()];
        let n: usize = cands.len();
        let n_checked: usize = self.geo_checked.iter().filter(|&&c| c).count();
        let count_kind =
            |k: GeoKind| -> usize { cands.iter().filter(|c: &&GeoCandidate| c.kind == k).count() };
        let (n_wall, n_col, n_door, n_win): (usize, usize, usize, usize) = (
            count_kind(GeoKind::Wall),
            count_kind(GeoKind::Column),
            count_kind(GeoKind::Door),
            count_kind(GeoKind::Window),
        );
        // beta.18 状态栏明示墙勾选段数与中心线长，无墙时给出原因
        let (wall_checked, wall_centerline): (usize, f64) = cands
            .iter()
            .zip(self.geo_checked.iter())
            .filter(|(c, ck)| c.kind == GeoKind::Wall && **ck)
            .fold((0usize, 0.0f64), |(n, l), (c, _)| (n + 1, l + c.length_m));
        let wall_note: String = if n_wall == 0 {
            "；未识别到墙候选（墙线可能在代理实体/隐藏层或未分幅，请看导入诊断与标红线）"
                .to_string()
        } else if wall_checked == 0 {
            format!("；墙候选 {n_wall} 段但未勾选，自动算量不会生成墙 m³，请勾选墙候选")
        } else {
            format!(
                "；墙已勾选 {wall_checked}/{n_wall} 段、中心线合计 {wall_centerline:.2}m，自动算量将生成墙 m³ 行（砌体/混凝土按图层指认分部）"
            )
        };
        // beta.34 A6 明示：可疑图层/S-结构参照墙默认未勾待核对
        let (susp_n, struct_n) = self.suspicious_wall_counts(&cands, &self.geo_checked);
        let susp_note: String = if susp_n + struct_n > 0 {
            format!(
                "；可疑图层墙 {susp_n} 段、S-结构参照墙 {struct_n} 段默认未勾选待核对/待指认（不按砌体计，确认是墙再勾选或先指认图层）"
            )
        } else {
            String::new()
        };
        // beta.6 明示（Hardy 评审 2/5）：已排除组段数+总长
        // （含楼梯层/孤立簇分项，防误伤独立建筑/附属平面，
        // 列表「已排除」组可见可勾回）；待指认已勾选段数+总长
        // （默认勾选进总计，汇总/导出警告同口径）
        let (mut excl_n, mut excl_len) = (0usize, 0.0f64);
        let (mut stair_n, mut stair_len) = (0usize, 0.0f64);
        let (mut iso_n, mut iso_len) = (0usize, 0.0f64);
        let (mut pend_n, mut pend_len) = (0usize, 0.0f64);
        for (c, ck) in cands.iter().zip(self.geo_checked.iter()) {
            if c.kind != GeoKind::Wall {
                continue;
            }
            if let Some(reason) = &c.exclusion_reason {
                excl_n += 1;
                excl_len += c.length_m;
                if reason.contains("楼梯图层") {
                    stair_n += 1;
                    stair_len += c.length_m;
                } else if reason.contains("孤立簇") {
                    iso_n += 1;
                    iso_len += c.length_m;
                }
            } else if c.material_class == WallMaterialClass::Unassigned && *ck {
                pend_n += 1;
                pend_len += c.length_m;
            }
        }
        let excl_note: String = if excl_n > 0 {
            format!(
                "；已排除 {excl_n} 段总长{excl_len:.1}m（其中楼梯层 {stair_n} 段{stair_len:.1}m、孤立簇 {iso_n} 段{iso_len:.1}m；真机重点核楼梯层墙是否误排，误伤在列表「已排除」组勾回或图层指认恢复）"
            )
        } else {
            String::new()
        };
        let pend_note: String = if pend_n > 0 {
            format!(
                "；⚠材质待指认已勾选 {pend_n} 段总长{pend_len:.1}m（进总计单独分部，生成后汇总/导出明示体积，结算前须指认）"
            )
        } else {
            String::new()
        };
        // beta.26 标红只在扫描完成算一次（scoped 图纸坐标与整图
        // 图元下标一致性：分幅时候选来自裁后图纸，标红按整图
        // 候选中心线判定，网格索引后真图约 14ms 一次性）
        self.cad_unclaimed_cache = self
            .cad_doc
            .as_ref()
            .map(|cad| unclaimed_wall_primitives(cad, &cands).into_iter().collect())
            .unwrap_or_default();
        self.geo_candidates = cands;
        self.geo_expanded_groups.clear();
        self.geo_group_visible.clear();
        self.geo_scanned_for = Some(d_id);
        self.geo_selected = None;
        self.status_text = if n == 0 {
            "几何识别：未识别到墙/柱/门/窗候选（双线墙/闭合柱/门弧/平行窗线）；请确认导入的是平面图且图纸单位正确，或手动量测".into()
        } else {
            format!(
                "几何识别{}：识别 {n} 个候选（墙 {n_wall}、柱 {n_col}、门 {n_door}、窗 {n_win}；按默认勾选阈值勾选 {n_checked} 个{}{wall_note}{susp_note}{excl_note}{pend_note}），请在右侧列表核对勾选、点「定位」查看后确认生成；未认领墙线已标红复核",
                match &scope {
                    Some(sc) => format!("（仅{}「{}」范围）", sc.source.label(), sc.name),
                    None => String::new(),
                },
                {
                    let fb = self.geo_feedback.summary_text();
                    if fb.is_empty() {
                        "（基准置信度≥60%）".to_string()
                    } else {
                        format!("；{fb}")
                    }
                }
            )
        };
    }

    /// beta.15 单一「自动算量」入口（评审步骤1/3）：生成算法已挪到
    /// gcsp-core::auto_takeoff（可测、金样 23.31m³），app 只做映射：
    /// 勾选的几何候选（墙中心线长+实测墙厚/柱截面/门窗规格）+
    /// 梁（图层汇总长，宽高参数占位）+ 房间（仅房间类图层闭合环，
    /// 不再把「其他」闭合环一律当房间）→ core 统一生成。
    /// 停用图层总长算墙：双线墙图层线长是中心线两倍（评审实测 +95%），
    /// 墙长只来自几何识别的中心线。旧 [几何识别]/[自动生成:构件汇总]
    /// 两套标记行由 core 一并清理，两个入口合并防重复计量。
    fn generate_auto_rows(&mut self, selected: &[GeoCandidate]) {
        let outcome = self.generate_auto_rows_for_scope(self.active_scope, selected, true, true);
        // beta.31 C5 生成说明进结果面板，不再进状态栏
        self.show_auto_result(outcome.status);
    }

    /// 一幅（scope_idx=Some）或整图（None）的自动算量。
    /// beta.29 A1 层高拦截：预填后分幅层高仍缺失则不生成（不拿
    /// 工程参数/默认 3.0 静默代替），状态提示填层高；整图层高
    /// （工程参数或默认 3.0）未经用户确认同样不生成，确认标记
    /// 见 whole_storey_confirmed_m。批量逐幅时 push_undo=false
    /// （调用方统一记一次撤销）、switch_tab=false（汇总后再切页）。
    fn generate_auto_rows_for_scope(
        &mut self,
        scope_idx: Option<usize>,
        selected: &[GeoCandidate],
        push_undo: bool,
        switch_tab: bool,
    ) -> AutoGenOutcome {
        let d_id: String = self.active_drawing_id();
        // beta.27 算量前按选定分幅楼层整图层高表预填层高（导入后
        // 改过楼层/恢复旧工程也生效；冲突候选只提示不预填）；
        // beta.29 整图无分幅时同样预填（层高表/文件名楼层）
        let storey_note = match scope_idx {
            Some(i) => self.prefill_storey_heights(Some(i), false),
            None if self.sheet_scopes.is_empty() => self.prefill_storey_heights(None, true),
            None => String::new(),
        };
        let storey_suffix = if storey_note.is_empty() {
            String::new()
        } else {
            format!("；{storey_note}")
        };
        let Some((cad, scope)) = self.scoped_cad_for(scope_idx) else {
            return AutoGenOutcome::blocked("请先导入图纸，再自动算量".into());
        };
        let scale: f64 = self.cad_scale_len();
        let pv = |name: &str, default: f64| -> f64 {
            self.doc
                .parameter_value(name)
                .filter(|v: &f64| v.is_finite() && *v > 0.0)
                .unwrap_or(default)
        };
        let pexpr = |name: &str| -> Option<String> {
            self.doc
                .parameter_value(name)
                .filter(|v: &f64| v.is_finite() && *v > 0.0)
                .map(|_| name.to_string())
        };
        // ---- beta.29 A1 层高确认拦截（预填之后）----
        let (storey_height_m, storey_height_expr) = match &scope {
            Some(sc) => match sc.storey_height_m.filter(|v| v.is_finite() && *v > 0.0) {
                Some(h) => (h, None),
                None => {
                    return AutoGenOutcome::blocked(format!(
                        "自动算量未生成：「{}」层高缺失（层高表未预填到该幅），请选定该幅后在分幅栏「层高m」框填该幅层高（如3.0）再算量；未用工程参数/默认3.0静默代替{storey_suffix}",
                        sc.name
                    ));
                }
            },
            None => {
                let (h, from_param) = self.whole_storey_height();
                if !self.whole_storey_confirmed() {
                    return AutoGenOutcome::blocked(format!(
                        "自动算量未生成：整图{}未经确认，请核对后点分幅栏「确认整图层高{h}m」按钮（或在工程参数中改「层高」）再算量；未静默按{h}m生成{storey_suffix}",
                        if from_param {
                            format!("层高（工程参数「层高」{h}m）")
                        } else {
                            "默认层高3.0m（工程参数「层高」缺失）".to_string()
                        }
                    ));
                }
                (h, pexpr("层高"))
            }
        };
        // ---- 楼层/层数/scope_tag（beta.29 A2）----
        let drawing_floor_txt: String = self
            .active_drawing_idx
            .and_then(|i: usize| self.doc.drawings.get(i))
            .map(|d: &SavedCadDrawing| d.floor.trim().to_string())
            .unwrap_or_default();
        let (floor_label, floor_count, scope_tag) = match &scope {
            Some(sc) => {
                // 分幅指定楼层优先，其次幅内图名推断，再次图纸楼层
                let label = if !sc.floor.trim().is_empty() {
                    sc.floor.trim().to_string()
                } else if let Some((f, _)) = infer_scope_floor(&cad, sc) {
                    f.label()
                } else {
                    drawing_floor_txt.clone()
                };
                // 层数：分幅手改/预填值优先，其次楼层区间推断
                let count = sc
                    .floor_count
                    .filter(|c| *c > 0)
                    .or_else(|| floor_mention_in_text(&label).map(|f| f.floor_count()))
                    .unwrap_or(1);
                (label, count, scope_tag_for(sc))
            }
            None => {
                // 整图：图纸楼层优先，推不出时文件名楼层后备
                let mention = floor_mention_in_text(&drawing_floor_txt)
                    .or_else(|| self.drawing_filename_floor().map(|(f, _)| f));
                let label = if !drawing_floor_txt.is_empty() {
                    drawing_floor_txt.clone()
                } else {
                    mention.map(|f| f.label()).unwrap_or_default()
                };
                let count = mention.map(|f| f.floor_count()).unwrap_or(1);
                // 整图 scope_tag 为空：core 旧格式标记，清整图旧行
                (label, count, String::new())
            }
        };
        let mut input = AutoTakeoffInput {
            params: AutoTakeoffParams {
                drawing_id: d_id.clone(),
                // beta.29 A2 分幅固定标识/标准层层数传 core：
                // 同图多幅互不删行，层数>1 时件数列乘层数
                scope_tag,
                floor_count,
                floor: floor_label,
                storey_height_m,
                storey_height_expr,
                default_wall_thickness_m: pv("墙厚", 0.24),
                default_wall_thickness_expr: pexpr("墙厚"),
                column_height_m: self
                    .doc
                    .parameter_value("柱高")
                    .filter(|v: &f64| v.is_finite() && *v > 0.0),
                column_height_expr: pexpr("柱高"),
                skirting_height_m: pv("踢脚高", 0.15),
                skirting_height_expr: pexpr("踢脚高"),
                include_wall_plaster: true,
                plaster_sides: 2.0,
                // beta.33 A3 砌筑净高扣梁高：工程参数「梁高」优先，
                // 无参数按默认 0.6m 粗估（预览/备注明示待核对）
                beam_height_m: Some(pv("梁高", 0.6)),
                beam_height_expr: pexpr("梁高"),
                // v1.2.0 分幅层高已填/整图已确认即已确认，不再标待补参数
                storey_height_confirmed: true,
                plaster_include_beam_side: self.plaster_include_beam_side,
                ..Default::default()
            },
            ..Default::default()
        };
        // beta.16 墙中心线网络：交点延伸/跨洞连通/洞口挂墙段/墙柱重叠，
        // 墙长只来自中心线（评审步骤4）；无端点墙段由网络 fallback 计入
        // beta.35 忽略区内候选不算量（批量生成路径同样过滤）
        let selected_owned: Vec<GeoCandidate> = selected
            .iter()
            .filter(|c| !self.in_ignore_zone(c.center.0, c.center.1))
            .cloned()
            .collect();
        let selected: &[GeoCandidate] = &selected_owned;
        // beta.35 A8 GZ 标注计数（忽略区内不计）
        let tie_texts: Vec<CadTextItem> = cad
            .text_items
            .iter()
            .filter(|t| !self.in_ignore_zone(t.x, t.y))
            .cloned()
            .collect();
        let tie_labels = count_tie_column_labels(&tie_texts, scale);
        let walls_sel: Vec<GeoCandidate> = selected
            .iter()
            .filter(|c| c.kind == GeoKind::Wall)
            .cloned()
            .collect();
        let openings_sel: Vec<GeoCandidate> = selected
            .iter()
            .filter(|c| matches!(c.kind, GeoKind::Door | GeoKind::Window))
            .cloned()
            .collect();
        // GZ 附近柱候选即构造柱本体，改由构造柱行计量，
        // 不再进普通柱/墙柱重叠扣减防双计（1.0m 内）
        let tie_pts: Vec<(f64, f64)> = tie_labels
            .iter()
            .flat_map(|(_, list)| list.iter().map(|l| (l.x, l.y)))
            .collect();
        let tie_near_raw = if scale > 0.0 { 1.0 / scale } else { 0.0 };
        let columns_sel: Vec<GeoCandidate> = selected
            .iter()
            .filter(|c| c.kind == GeoKind::Column)
            .filter(|c| {
                tie_pts.iter().all(|(x, y)| {
                    (c.center.0 - x).abs() > tie_near_raw || (c.center.1 - y).abs() > tie_near_raw
                })
            })
            .cloned()
            .collect();
        let storey_h: f64 = input.params.storey_height_m;
        // v1.3.0-beta.1 重新生成回填：先收割本图纸本图幅旧逐笔
        // 行段记录（人工扣减/逐段高度/确认/拆分叶段），生成时
        // 按段 ID 回填 AutoWallInput，旧行被 core 清理后不丢失
        let seg_scope_tag = input.params.scope_tag.clone();
        let seg_scope_name = scope.as_ref().map(|sc| sc.name.clone()).unwrap_or_default();
        let harvested_segs: Vec<WallSegmentRecord> = self
            .doc
            .rows
            .iter()
            .filter_map(|r| r.seg.clone())
            .filter(|sg| sg.drawing_id == d_id && sg.scope_tag == seg_scope_tag)
            .collect();
        let mut seg_split_parents: HashMap<String, String> = HashMap::new();
        let network = build_wall_network(&cad, &walls_sel, &openings_sel, &columns_sel, storey_h);
        // beta.27 洞口挂载回填：source_index 精确对应 openings_sel
        // 下标，挂载墙厚/未挂载状态回填到门窗输入（洞口只扣挂载
        // 墙厚组、未挂载不扣墙体积/抹灰仍按樘计数），不靠中心点猜
        let mut mount_of: HashMap<usize, Option<f64>> = HashMap::new();
        for seg in &network.segments {
            // 第3批：本段人工改墙厚时洞口挂载厚随有效厚，
            // 洞口面积归到改厚后的墙厚组（不串扣图示厚组）
            let manual_t = harvested_segs
                .iter()
                .find(|sg| sg.id == seg.id)
                .and_then(|sg| sg.manual_thickness_m);
            for o in &seg.openings {
                if let Some(i) = o.source_index {
                    mount_of.insert(
                        i,
                        Some(
                            manual_t
                                .unwrap_or_else(|| o.wall_thickness_m.unwrap_or(seg.thickness_m)),
                        ),
                    );
                }
            }
        }
        for o in &network.unmounted_openings {
            if let Some(i) = o.source_index {
                mount_of.insert(i, None);
            }
        }
        let (mut mounted_dw, mut unmounted_dw) = (0usize, 0usize);
        // beta.29 A3 墙材质按图层指认：指认为「混凝土墙」的图层
        // 墙段传 Concrete 进混凝土墙分部，其余砌体
        let assignments: Vec<LayerAssignment> = self.effective_assignments();
        if network.segments.is_empty() {
            // 无墙网段（无端点候选）：无段 ID，走 core 分组行，
            // 不臆造段 ID（逐笔追溯不可用，状态/备注明示）
            for c in &walls_sel {
                let mut w = AutoWallInput::new(c.length_m, c.width_m);
                w.layer = c.layer.clone();
                w.source_label = c.label.clone();
                w.material = if c.is_concrete_wall {
                    WallMaterial::Concrete
                } else {
                    wall_material_for_layer(&c.layer, &assignments)
                };
                input.walls.push(w);
            }
        } else {
            // v1.3.0-beta.1 逐笔接线：每段带稳定段 ID+端点+标记
            // 进 core 逐笔行；旧行人工状态（扣减/高度/确认）与
            // 人工拆分叶段按段 ID 回填；柱重叠组总量按段长分摊
            // （distribute…，不再全压第一段）；无端点 fallback 长
            // 无段 ID，进 core「无段ID汇总」行。
            let seg_start = input.walls.len();
            for seg in &network.segments {
                let opening_m3: f64 = seg
                    .openings
                    .iter()
                    .map(|o| o.width_m * o.height_m * seg.thickness_m)
                    .sum();
                let material = wall_material_for_layer(&seg.layer, &assignments);
                let base_label = format!(
                    "墙中心线段 {} 长{:.2}m 厚{:.2}m{}",
                    seg.id,
                    seg.length_m,
                    seg.thickness_m,
                    if seg.openings.is_empty() {
                        String::new()
                    } else {
                        format!(" 挂洞口{}个", seg.openings.len())
                    }
                );
                // 人工拆分叶段（split_parent=本段）：按叶段长比例
                // 展开，端点沿本段插值，洞口扣减按比例分摊
                let mut leaves: Vec<&WallSegmentRecord> = harvested_segs
                    .iter()
                    .filter(|sg| sg.split_parent == seg.id)
                    .collect();
                if leaves.len() >= 2 {
                    let (ax, ay) = seg.a;
                    let (dx, dy) = (seg.b.0 - ax, seg.b.1 - ay);
                    let denom = dx * dx + dy * dy;
                    leaves.sort_by(|x, y| {
                        let proj = |sg: &WallSegmentRecord| match (sg.a, sg.b) {
                            (Some(p), Some(q)) if denom > 0.0 => {
                                (((p.0 + q.0) / 2.0 - ax) * dx + ((p.1 + q.1) / 2.0 - ay) * dy)
                                    / denom
                            }
                            _ => 0.0,
                        };
                        proj(x).total_cmp(&proj(y))
                    });
                    let leaf_total: f64 = leaves.iter().map(|l| l.length_m.max(0.0)).sum();
                    let mut cum = 0.0f64;
                    for leaf in &leaves {
                        let frac = if leaf_total > 0.0 {
                            leaf.length_m.max(0.0) / leaf_total
                        } else {
                            1.0 / leaves.len() as f64
                        };
                        let p0 = (ax + dx * cum, ay + dy * cum);
                        cum += frac;
                        let p1 = (ax + dx * cum, ay + dy * cum);
                        let mut flags = seg.flags.clone();
                        if !flags.iter().any(|f| f == "人工拆分") {
                            flags.push("人工拆分".to_string());
                        }
                        let mut w = AutoWallInput::new(seg.length_m * frac, seg.thickness_m)
                            .with_segment(leaf.id.clone(), Some(p0), Some(p1))
                            .with_segment_flags(flags)
                            .with_confirmed(leaf.confirmed)
                            .with_manual_deduction_typed(
                                leaf.manual_deduction_m3,
                                leaf.manual_deduction_kind,
                                leaf.manual_deduction_source_key.clone(),
                                leaf.manual_deduction_note.clone(),
                            );
                        if let Some(h) = leaf.height_m {
                            w = w.with_height_m(h);
                        }
                        // 第3批：叶段人工改墙厚回填保留
                        w.manual_thickness_m = leaf.manual_thickness_m;
                        w.layer = seg.layer.clone();
                        w.material = material;
                        w.source_label = format!("{base_label}（人工拆分叶段{}）", leaf.id);
                        w.opening_deduction_m3 = opening_m3 * frac;
                        seg_split_parents.insert(leaf.id.clone(), seg.id.clone());
                        input.walls.push(w);
                    }
                    continue;
                }
                let old = harvested_segs
                    .iter()
                    .find(|sg| sg.id == seg.id && sg.split_parent.is_empty());
                let mut w = AutoWallInput::new(seg.length_m, seg.thickness_m)
                    .with_segment(seg.id.clone(), Some(seg.a), Some(seg.b))
                    .with_segment_flags(seg.flags.clone());
                if let Some(old) = old {
                    w = w.with_confirmed(old.confirmed).with_manual_deduction_typed(
                        old.manual_deduction_m3,
                        old.manual_deduction_kind,
                        old.manual_deduction_source_key.clone(),
                        old.manual_deduction_note.clone(),
                    );
                    if let Some(h) = old.height_m {
                        w = w.with_height_m(h);
                    }
                    // 第3批：人工改墙厚回填保留（洞口扣减
                    // opening_m3 为图示厚口径，core 按比例换算）
                    w.manual_thickness_m = old.manual_thickness_m;
                }
                w.layer = seg.layer.clone();
                w.material = material;
                w.source_label = base_label;
                // 洞口扣减体积=Σ洞宽×洞高×墙厚（跨洞连通后扣，不双扣）
                w.opening_deduction_m3 = opening_m3;
                input.walls.push(w);
            }
            // 墙柱重叠组总量按段长比例分摊到各逐笔段（禁止全压
            // 第一段）；fallback 无段长不参与分摊
            if network.column_overlap_deduction_m3 > 0.0 {
                distribute_column_overlap_deduction_by_length(
                    &mut input.walls[seg_start..],
                    network.column_overlap_deduction_m3,
                );
            }
            // 无端点 fallback 墙长（网络计入 by_thickness 但无 segment）
            let seg_len: f64 = network.segments.iter().map(|x| x.length_m).sum();
            let extra: f64 = network.total_centerline_m - seg_len;
            if extra > 0.01 {
                let mut w = AutoWallInput::new(extra, pv("墙厚", 0.24));
                w.source_label = "无端点墙候选中心线长（fallback，无段ID汇总）".into();
                // fallback 段无图层归属：入选墙候选全部为混凝土墙
                // 指认时才按混凝土计，混合/未指认按砌体（状态栏明示段数）
                if !walls_sel.is_empty()
                    && walls_sel.iter().all(|c| {
                        c.is_concrete_wall
                            || wall_material_for_layer(&c.layer, &assignments)
                                == WallMaterial::Concrete
                    })
                {
                    w.material = WallMaterial::Concrete;
                }
                input.walls.push(w);
            }
        }
        for c in &columns_sel {
            let mut col = AutoColumnInput::new(c.area_m2, 1);
            col.layer = c.layer.clone();
            col.source_label = c.label.clone();
            input.columns.push(col);
        }
        // beta.35 A8 构造柱输入：按编号计数，截面/柱高预览填写
        // 优先，未填占位（所在墙厚×墙厚+马牙槎120mm、柱高净高）
        // 并标待补；所在墙厚取标注附近墙候选厚度的众数
        for (code, list) in &tie_labels {
            let mut thick_counts: BTreeMap<i64, usize> = BTreeMap::new();
            for l in list {
                if let Some(w) = walls_sel.iter().min_by(|a, b| {
                    let da = (a.center.0 - l.x).powi(2) + (a.center.1 - l.y).powi(2);
                    let db = (b.center.0 - l.x).powi(2) + (b.center.1 - l.y).powi(2);
                    da.total_cmp(&db)
                }) {
                    *thick_counts
                        .entry((w.width_m * 1000.0).round() as i64)
                        .or_insert(0) += 1;
                }
            }
            let wall_t_mm = thick_counts
                .iter()
                .max_by_key(|(_, n)| *n)
                .map(|(t, _)| *t)
                .filter(|t| *t > 0);
            let placeholder_mm = wall_t_mm.unwrap_or_else(|| (pv("墙厚", 0.24) * 1000.0) as i64);
            let get = |field: &str| {
                self.tie_overrides
                    .get(&format!("{code}|{field}"))
                    .copied()
                    .filter(|v| *v > 0.0)
            };
            let (w_mm, d_mm, tooth_mm, h_m) = (get("w"), get("d"), get("tooth"), get("h"));
            let mut tie = AutoTieColumnInput::new(
                code.clone(),
                list.len() as u32,
                w_mm.unwrap_or(placeholder_mm as f64) / 1000.0,
                d_mm.unwrap_or(placeholder_mm as f64) / 1000.0,
            );
            tie.tooth_width_m = tooth_mm.unwrap_or(120.0) / 1000.0;
            tie.height_m = h_m;
            tie.wall_thickness_m = wall_t_mm.map(|t| t as f64 / 1000.0);
            tie.section_confirmed = w_mm.is_some() && d_mm.is_some() && h_m.is_some();
            tie.layer = list.first().map(|l| l.layer.clone()).unwrap_or_default();
            tie.source_label = format!("GZ标注计数{}处", list.len());
            input.tie_columns.push(tie);
        }
        // 门窗：编号规格优先，门窗表文字尺寸覆盖编号推算（评审步骤5）
        // beta.34 A5：门窗表带编号匹配——有编号只按编号对尺寸，
        // 表里无此编号不套同类别第一条；无编号才按类别+宽度回退
        let schedule = parse_door_window_schedule_entries(
            &cad.text_items
                .iter()
                .map(|t| t.text.clone())
                .collect::<Vec<String>>(),
        );
        for (oi, c) in openings_sel.iter().enumerate() {
            let (kind, hname, hdef) = if c.kind == GeoKind::Door {
                (DoorWindowKind::Door, "门高", 2.1)
            } else {
                (DoorWindowKind::Window, "窗高", 1.5)
            };
            let mut width_m: f64 = c
                .spec_width_mm
                .map(|v| v / 1000.0)
                .filter(|v| *v > 0.0)
                .unwrap_or(c.length_m);
            let dw_key = format!(
                "{}{}",
                if kind == DoorWindowKind::Door {
                    "门"
                } else {
                    "窗"
                },
                spec_width_mm(width_m)
            );
            let height_from_spec = c.spec_height_mm.filter(|v| *v > 0.0).is_some();
            let mut height_m: f64 = c
                .spec_height_mm
                .map(|v| v / 1000.0)
                .filter(|v| *v > 0.0)
                .or_else(|| self.dw_height_overrides.get(&dw_key).copied())
                .unwrap_or_else(|| pv(hname, hdef));
            // A4 未确认：无编号高、无分组填写、无工程参数时占位
            let mut height_confirmed = height_from_spec
                || self.dw_height_overrides.contains_key(&dw_key)
                || self.doc.parameter_value(hname).is_some_and(|v| v > 0.0);
            let cat = if kind == DoorWindowKind::Door {
                "门"
            } else {
                "窗"
            };
            if let Some(entry) = match_door_window_schedule(
                &schedule,
                c.spec_code.as_deref(),
                cat,
                Some(width_m * 1000.0),
            ) {
                width_m = entry.width_mm / 1000.0;
                height_m = entry.height_mm / 1000.0;
                height_confirmed = true;
            }
            let mut dw = AutoDoorWindowInput::new(kind, width_m, height_m, 1);
            dw.height_confirmed = height_confirmed;
            dw.layer = c.layer.clone();
            dw.source_label = c.label.clone();
            if let Some(code) = &c.spec_code {
                dw = dw.with_spec_code(code.clone());
            }
            dw = match mount_of.get(&oi) {
                Some(Some(t)) => {
                    mounted_dw += 1;
                    dw.with_mounted_wall_thickness(*t)
                }
                Some(None) => {
                    unmounted_dw += 1;
                    dw.mark_unmounted()
                }
                // 网络未返回该洞口（旧数据无 source_index）：保持
                // 未指明口径，core 扣默认墙厚组并在警告明示
                None => dw,
            };
            input.door_windows.push(dw);
        }
        // 梁：几何识别暂不判梁，取梁图层汇总长（梁线多为双线，
        // 总长/2 近似中心线，宽高参数占位请按实际改，状态栏明示）
        for sum in category_summaries(&cad, scale) {
            if sum.category == ComponentCategory::Beam && sum.total_length_m > 0.0 {
                let mut b =
                    AutoBeamInput::new(sum.total_length_m / 2.0, pv("梁宽", 0.25), pv("梁高", 0.5));
                b.layer = sum.layers.join("/");
                b.source_label = "梁图层汇总长/2 近似中心线，宽高占位请按实际改".into();
                input.beams.push(b);
            }
        }
        // beta.16 房间：墙线围合求面（净面积/净周长/文字命名/踢脚扣实际
        // 门宽，评审步骤6）；求面为空时回退房间类图层闭合环
        // beta.19 评审：房间洞口面积按每间实际相邻门窗算，
        // 不再每间扣全图门窗（旧 opening_total 扣每一间）
        let faces = detect_room_faces(&cad, &walls_sel, &openings_sel);
        // beta.27 房间覆盖率自检：cad 以最大墙簇包围盒估算图幅
        // 建筑面积（不拿图框面积冒充），传 core 做覆盖率警告；
        // 估算口径与覆盖率在状态栏明示（见下方 coverage_note）
        let coverage = cad_check_room_coverage(&cad, &faces, &walls_sel);
        input.estimated_building_area_m2 = coverage
            .estimated_building_area_m2
            .filter(|a| a.is_finite() && *a > 0.0);
        // beta.29 房间桥接缺口：围合时桥接的无墙段（bridged_length_m）
        // 不计踢脚/墙面，周长先扣桥接长再传 core（门宽另扣踢脚）
        let mut bridged_total_m: f64 = 0.0;
        let mut bridged_rooms: usize = 0;
        if !faces.is_empty() {
            for f in &faces {
                let bridged = if f.bridged_length_m.is_finite() {
                    f.bridged_length_m.clamp(0.0, f.net_perimeter_m.max(0.0))
                } else {
                    0.0
                };
                let perimeter_m = (f.net_perimeter_m - bridged).max(0.0);
                if perimeter_m <= 0.05 {
                    continue;
                }
                if bridged > 0.01 {
                    bridged_total_m += bridged;
                    bridged_rooms += 1;
                }
                let mut r = AutoRoomInput::new(f.name.clone(), f.net_area_m2, perimeter_m);
                // 桥接长含门洞间隙：踢脚扣减取 max(桥接, 门宽)，
                // 门宽只扣桥接未覆盖部分，防同一门洞双扣；
                // 且不得 ≥ 扣桥接后周长（core 校验），封顶留 0.01
                r.door_width_total_m = (f.door_width_total_m - f.door_width_total_m.min(bridged))
                    .max(0.0)
                    .min((perimeter_m - 0.01).max(0.0));
                r.opening_area_m2 = f.opening_area_m2;
                r.layer = "墙线围合".into();
                if bridged > 0.01 {
                    r.source_label = format!(
                        "墙线围合周长{:.2}m扣桥接缺口{bridged:.2}m（踢脚/墙面按{perimeter_m:.2}m计）",
                        f.net_perimeter_m
                    );
                }
                input.rooms.push(r);
            }
        } else {
            let mut room_n = 0usize;
            for (lname, stat) in &cad.layers {
                let up = lname.to_uppercase();
                if !(up.contains("ROOM") || lname.contains("房间") || lname.contains("地面")) {
                    continue;
                }
                for reg in &stat.closed_regions {
                    room_n += 1;
                    let mut r = AutoRoomInput::new(
                        format!("房间{room_n}"),
                        reg.area_raw * scale * scale,
                        reg.perimeter_raw * scale,
                    );
                    // 回退分支同样按间算：门窗参考点距本环 bounds
                    // 边缘 ≤0.6m 才计入本间（内墙门窗可同时计两侧）
                    let tol_raw = if scale > 0.0 { 0.6 / scale } else { 0.0 };
                    let (mut dw, mut oa) = (0.0f64, 0.0f64);
                    for o in &openings_sel {
                        let (ox, oy) = o.center;
                        let dx = (reg.bounds.0 - ox).max(ox - reg.bounds.2).max(0.0);
                        let dy = (reg.bounds.1 - oy).max(oy - reg.bounds.3).max(0.0);
                        let inside = ox >= reg.bounds.0
                            && ox <= reg.bounds.2
                            && oy >= reg.bounds.1
                            && oy <= reg.bounds.3;
                        let edge_dist = if inside {
                            (ox - reg.bounds.0)
                                .min(reg.bounds.2 - ox)
                                .min(oy - reg.bounds.1)
                                .min(reg.bounds.3 - oy)
                        } else {
                            (dx * dx + dy * dy).sqrt()
                        };
                        if edge_dist <= tol_raw {
                            let w = o
                                .spec_width_mm
                                .map(|v| v / 1000.0)
                                .filter(|v| *v > 0.0)
                                .unwrap_or(o.length_m);
                            let h = o
                                .spec_height_mm
                                .map(|v| v / 1000.0)
                                .filter(|v| *v > 0.0)
                                .unwrap_or(if o.kind == GeoKind::Door { 2.1 } else { 1.5 });
                            if o.kind == GeoKind::Door {
                                dw += w;
                            }
                            oa += w * h;
                        }
                    }
                    r.door_width_total_m = dw;
                    r.opening_area_m2 = oa;
                    r.layer = lname.clone();
                    input.rooms.push(r);
                }
            }
        }
        // 覆盖率按实际入表房间算（求面为空走图层闭合环回退时
        // cad 报告的房间数为 0，不能拿它判覆盖率）
        let room_areas: Vec<f64> = input.rooms.iter().map(|r| r.area_m2).collect();
        let coverage_check =
            core_check_room_coverage(&room_areas, input.estimated_building_area_m2);
        let wall_seg_count: usize = input.walls.len();
        let wall_centerline_m: f64 = input.walls.iter().map(|w| w.centerline_length_m).sum();
        if input.walls.is_empty()
            && input.columns.is_empty()
            && input.tie_columns.is_empty()
            && input.beams.is_empty()
            && input.door_windows.is_empty()
            && input.rooms.is_empty()
        {
            return AutoGenOutcome::blocked(
                "自动算量：未生成计算行——未勾选任何墙/柱/门窗候选且无梁/房间图层（墙 m³ 需勾选墙候选；先点「几何识别」看墙段数与勾选状态）"
                    .into(),
            );
        }
        if push_undo {
            self.push_undo();
        }
        match apply_auto_takeoff(&mut self.doc, &input) {
            Ok(out) => {
                // beta.34 重新生成成功：清除步骤失效标记
                self.cad_stale_from = None;
                // v1.3.0-beta.1 段几何落盘：core 逐笔行来源标签
                // 绑定段 ID，app 按段 ID 把端点/图幅/标记/人工
                // 状态回填 CalcRow.seg 随工程保存，保存重开后
                // 定位精确（不解析备注坐标、不靠图层启发式）。
                // 保留的人工覆盖/锁定旧行已有 seg，不覆盖。
                let seg_mark = auto_takeoff_mark_prefix(&d_id, &seg_scope_tag);
                // beta.7 部位带入：自动生成行 location 为空时填
                // 分幅楼层（无楼层退分幅名/区域名）；core 已带或
                // 人工手填（保留行）不覆盖。整图无楼层则留空待填。
                let auto_location = if !input.params.floor.trim().is_empty() {
                    input.params.floor.trim().to_string()
                } else {
                    seg_scope_name.trim().to_string()
                };
                if !auto_location.is_empty() {
                    for row in &mut self.doc.rows {
                        if row.location.trim().is_empty() && row.note.contains(&seg_mark) {
                            row.location = auto_location.clone();
                        }
                    }
                }
                // 第3批 防重复计量：同段已有拾取行时，自动行
                // 生成后删除拾取行只保留一条（人工墙高/墙厚已
                // 经 harvested_segs 回填进自动行；锁定/人工覆盖
                // 的拾取行不删，状态明示待人工处理）
                let auto_seg_ids: HashSet<String> = input
                    .walls
                    .iter()
                    .map(|w| w.segment_id.clone())
                    .filter(|id| !id.is_empty())
                    .collect();
                let mut picked_removed = 0usize;
                let mut picked_retained = 0usize;
                self.doc.rows.retain(|r| {
                    let is_picked_dupe = r.note.contains("[拾取墙段]")
                        && r.seg.as_ref().is_some_and(|sg| {
                            sg.drawing_id == d_id
                                && sg.scope_tag == seg_scope_tag
                                && auto_seg_ids.contains(&sg.id)
                        });
                    if !is_picked_dupe {
                        return true;
                    }
                    if r.locked || r.manual_override {
                        picked_retained += 1;
                        true
                    } else {
                        picked_removed += 1;
                        false
                    }
                });
                let mut seg_filled = 0usize;
                let mut seg_manual_total = 0.0f64;
                let mut seg_confirmed_n = 0usize;
                for row in &mut self.doc.rows {
                    if row.seg.is_some() || !row.note.contains(&seg_mark) {
                        continue;
                    }
                    let Some(sid) = seg_id_from_row(row) else {
                        continue;
                    };
                    let Some(w) = input.walls.iter().find(|w| w.segment_id == sid) else {
                        continue;
                    };
                    let default_height_expr = if w.height_m.is_some() {
                        harvested_segs
                            .iter()
                            .find(|sg| sg.id == sid)
                            .map(|sg| sg.default_height_expr.clone())
                            .unwrap_or_default()
                    } else {
                        seg_formula_height_expr(&row.formula).unwrap_or_default()
                    };
                    row.seg = Some(WallSegmentRecord {
                        id: sid.clone(),
                        a: w.segment_a,
                        b: w.segment_b,
                        drawing_id: d_id.clone(),
                        scope_tag: seg_scope_tag.clone(),
                        scope_name: seg_scope_name.clone(),
                        layer: w.layer.clone(),
                        length_m: w.centerline_length_m,
                        thickness_m: w.thickness_m.unwrap_or(0.0),
                        manual_thickness_m: w.manual_thickness_m,
                        height_m: w.height_m,
                        default_height_expr,
                        flags: w.segment_flags.clone(),
                        confirmed: w.confirmed,
                        manual_deduction_m3: w.manual_deduction_m3,
                        manual_deduction_note: w.manual_deduction_note.clone(),
                        manual_deduction_kind: w.manual_deduction_kind,
                        manual_deduction_source_key: w.manual_deduction_source_key.clone(),
                        auto_deductions: harvested_segs
                            .iter()
                            .find(|sg| sg.id == sid)
                            .map(|sg| sg.auto_deductions.clone())
                            .unwrap_or_default(),
                        opening_deduction_completeness: Default::default(),
                        split_parent: seg_split_parents.get(&sid).cloned().unwrap_or_default(),
                        rule_version: harvested_segs
                            .iter()
                            .find(|sg| sg.id == sid)
                            .map(|sg| sg.rule_version.clone())
                            .filter(|v| !v.is_empty())
                            .unwrap_or_else(|| "v1".into()),
                        param_snapshot: harvested_segs
                            .iter()
                            .find(|sg| sg.id == sid)
                            .map(|sg| sg.param_snapshot.clone())
                            .unwrap_or_default(),
                        updated_at: harvested_segs
                            .iter()
                            .find(|sg| sg.id == sid)
                            .map(|sg| sg.updated_at.clone())
                            .unwrap_or_default(),
                        verified_at: harvested_segs
                            .iter()
                            .find(|sg| sg.id == sid)
                            .map(|sg| sg.verified_at.clone())
                            .unwrap_or_default(),
                        material_label: w.material.label().to_string(),
                        material_basis: w.material_basis.clone(),
                        exclusion_reason: w.exclusion_reason.clone(),
                    });
                    if w.confirmed && !row.locked && !row.manual_override {
                        row.review_status = ReviewStatus::Verified;
                        seg_confirmed_n += 1;
                    }
                    seg_manual_total += w.manual_deduction_m3;
                    seg_filled += 1;
                }
                let start: usize = self
                    .doc
                    .rows
                    .iter()
                    .rposition(|r: &CalcRow| r.level == 0)
                    .unwrap_or(0);
                self.selected_row_idx = Some(start);
                if switch_tab {
                    self.tab = WorkspaceTab::TreeTable;
                }
                self.recalc_cache();
                self.load_row_into_draft(start);
                self.is_dirty = true;
                // beta.27 覆盖率显示：core 警告已含覆盖率时不重复，
                // 无房间/回退房间时 core 不判，补 cad 覆盖率警告
                let coverage_note = match (
                    coverage_check.estimated_building_area_m2,
                    coverage_check.coverage_ratio,
                ) {
                    (Some(est), Some(ratio)) => {
                        let warn = match &coverage_check.warning {
                            Some(w) if !out.warnings.iter().any(|x| x.contains("房间覆盖率")) =>
                            {
                                format!("；⚠{w}")
                            }
                            _ => String::new(),
                        };
                        format!(
                            "；房间覆盖率 {:.1}%（房间净面积 {:.2}m²/{}间，图幅建筑面积估算 {:.2}m²，{}）{warn}",
                            ratio * 100.0,
                            coverage_check.room_net_area_m2,
                            coverage_check.room_count,
                            est,
                            coverage.estimate_basis
                        )
                    }
                    _ => String::new(),
                };
                let mount_note = if mounted_dw + unmounted_dw > 0 {
                    format!(
                        "；门窗挂载墙段 {mounted_dw} 樘（洞口只扣挂载墙厚组）{}",
                        if unmounted_dw > 0 {
                            format!(
                                "、未挂载 {unmounted_dw} 樘（未落到墙段，不扣墙体积/抹灰，请核对墙识别）"
                            )
                        } else {
                            String::new()
                        }
                    )
                } else {
                    String::new()
                };
                let (concrete_seg_count, concrete_len_m) = input
                    .walls
                    .iter()
                    .filter(|w| w.material == WallMaterial::Concrete)
                    .fold((0usize, 0.0f64), |(n, l), w| {
                        (n + 1, l + w.centerline_length_m)
                    });
                let scope_note = match &scope {
                    Some(sc) => format!(
                        "；本幅「{}」层高{storey_height_m}m{}",
                        sc.name,
                        if floor_count > 1 {
                            format!("、按{floor_count}层计（件数列×{floor_count}）")
                        } else {
                            String::new()
                        }
                    ),
                    None if floor_count > 1 => {
                        format!("；整图按{floor_count}层计（件数列×{floor_count}）")
                    }
                    None => String::new(),
                };
                let concrete_note = if concrete_seg_count > 0 {
                    format!(
                        "；混凝土墙{concrete_seg_count}段/{concrete_len_m:.2}m按图层指认进混凝土墙分部"
                    )
                } else {
                    String::new()
                };
                let tie_note = if out.tie_column_count > 0 {
                    format!(
                        "；构造柱{}根混凝土{:.2}m³（GZ标注按编号计数）、从砌体扣除{:.2}m³",
                        out.tie_column_count,
                        out.tie_column_volume_m3,
                        out.tie_column_masonry_deduction_m3
                    )
                } else {
                    String::new()
                };
                let bridged_note = if bridged_total_m > 0.01 {
                    format!(
                        "；房间周长已扣桥接缺口{bridged_total_m:.2}m（{bridged_rooms}间，踢脚/墙面不计无墙段）"
                    )
                } else {
                    String::new()
                };
                let mut status = format!(
                    "自动算量已生成 {} 项（墙 {} 段、中心线 {:.2}m、墙体积 {:.2}m³ 按材质/墙厚分组扣洞口、门窗 {} 樘按规格、旧双入口行清理 {} 行{}）；墙长来自中心线不再用图层总长，梁长为图层汇总/2 近似、门窗高为参数/占位，请逐行核对{}{}{}{}{}{}{}{}{}",
                    out.item_count,
                    wall_seg_count,
                    wall_centerline_m,
                    out.wall_volume_m3,
                    out.door_count + out.window_count + out.door_window_count,
                    out.removed_old_rows,
                    if out.retained_manual_rows > 0 {
                        format!(
                            "，保留人工覆盖/锁定 {} 行待人工处理",
                            out.retained_manual_rows
                        )
                    } else {
                        String::new()
                    },
                    if wall_seg_count == 0 {
                        "；注意：本次无墙段入选，未生成墙 m³ 行（请在几何识别列表勾选墙候选，或确认墙图层未被指认排除/未分幅外）"
                    } else {
                        ""
                    },
                    if out.warnings.is_empty() {
                        String::new()
                    } else {
                        format!("；警告：{}", out.warnings.join("；"))
                    },
                    mount_note,
                    tie_note,
                    coverage_note,
                    scope_note,
                    concrete_note,
                    bridged_note,
                    storey_suffix
                );
                if seg_filled > 0 {
                    status.push_str(&format!(
                        "；逐笔墙段 {seg_filled} 段一段一行（点来源列在图上圈段，右栏「选中」页改人工扣减/高度/确认/拆分；已确认 {seg_confirmed_n} 段绿灯、其余红灯待核对；人工扣减合计 {seg_manual_total:.4}m³ 与自动扣减分开记账）"
                    ));
                }
                if picked_removed > 0 || picked_retained > 0 {
                    status.push_str(&format!(
                        "；同段拾取行已删除{picked_removed}行只保留自动行一条（人工墙高/墙厚已回填）{}",
                        if picked_retained > 0 {
                            format!(
                                "，另有{picked_retained}行锁定/人工覆盖拾取行未删，请人工处理防重复计量"
                            )
                        } else {
                            String::new()
                        }
                    ));
                }
                AutoGenOutcome {
                    generated: true,
                    item_count: out.item_count,
                    wall_volume_m3: out.wall_volume_m3,
                    status,
                }
            }
            Err(e) => {
                AutoGenOutcome::blocked(format!("自动算量失败，未改动计算书：{e}{storey_suffix}"))
            }
        }
    }

    /// 几何识别确认生成：走单一自动算量入口（与「自动算量」按钮同路，
    /// 同一标记清理，不会重复计量）。
    fn generate_geo_rows(&mut self) {
        let d_id: String = self.active_drawing_id();
        if self.cad_doc.is_none() || self.geo_scanned_for.as_deref() != Some(d_id.as_str()) {
            self.show_auto_result("几何识别：请先点「几何识别」扫描当前图纸，再确认生成".into());
            return;
        }
        let selected: Vec<GeoCandidate> = self
            .geo_candidates
            .iter()
            .zip(self.geo_checked.iter())
            .filter(|&(_, &c)| c)
            .map(|(c, _)| c.clone())
            .collect();
        if selected.is_empty() {
            self.show_auto_result(
                "几何识别：未勾选任何候选，未生成计算行（可在列表中勾选或点全选）".into(),
            );
            return;
        }
        self.generate_auto_rows(&selected);
    }

    /// 「自动算量」一键入口（原「按构件生成计算式」）：先几何扫描，
    /// 按默认勾选阈值取候选，再走单一自动算量生成。停用图层总长算墙。
    fn generate_component_rows(&mut self) {
        if self.cad_doc.is_none() {
            self.show_auto_result("请先导入图纸，再自动算量".into());
            return;
        }
        self.scan_geometry();
        let selected: Vec<GeoCandidate> = self
            .geo_candidates
            .iter()
            .zip(self.geo_checked.iter())
            .filter(|&(_, &c)| c)
            .map(|(c, _)| c.clone())
            .collect();
        self.generate_auto_rows(&selected);
    }

    /// beta.29 A2 计算全部平面图幅：逐幅扫描（默认勾选口径）+
    /// 逐幅生成，每幅 scope_tag 独立、互不删行；排除幅（封面/
    /// 说明/立面等）与未知幅跳过，层高缺失的平面幅跳过并汇总
    /// 提示填层高（不静默用默认层高），其余幅照常生成。
    /// 当前选定分幅/几何勾选列表不被批量过程改动。
    fn generate_all_plan_scopes(&mut self) {
        let Some(cad) = self.cad_doc.clone() else {
            self.show_auto_result("请先导入图纸，再计算全部平面图幅".into());
            return;
        };
        if self.sheet_scopes.is_empty() {
            self.show_auto_result(
                "计算全部平面图幅：尚未分幅，请先点「自动分幅」（或整图确认层高后点「自动算量」）"
                    .into(),
            );
            return;
        }
        // 先全幅预填楼层/层数/层高，再逐幅生成（层高缺失幅在
        // 生成入口被拦截跳过，原因进汇总）
        let storey_note = self.prefill_storey_heights(None, true);
        let kinds: Vec<SheetKind> = self
            .sheet_scopes
            .iter()
            .map(|sc| classify_sheet_kind(&cad, sc).0)
            .collect();
        let plan_indices: Vec<usize> = kinds
            .iter()
            .enumerate()
            .filter(|(_, k)| **k == SheetKind::Plan)
            .map(|(i, _)| i)
            .collect();
        let excluded_n = kinds.iter().filter(|k| **k == SheetKind::Excluded).count();
        let unknown_n = kinds.iter().filter(|k| **k == SheetKind::Unknown).count();
        if plan_indices.is_empty() {
            self.show_auto_result(format!(
                "计算全部平面图幅：未检出平面图幅（排除幅{excluded_n}、未知幅{unknown_n}），未知幅请逐幅选定核对后单幅算量{}",
                if storey_note.is_empty() {
                    String::new()
                } else {
                    format!("；{storey_note}")
                }
            ));
            return;
        }
        // beta.34 A7 去重：同楼栋同楼层/同名拷贝只算一幅，
        // 其余跳过并在结果明示（预览已列楼栋/楼层与重复组）
        let (keep_indices, dup_skipped) = self.plan_scope_dedup(&plan_indices);
        let dup_note = if dup_skipped.is_empty() {
            String::new()
        } else {
            format!(
                "；去重跳过{}幅重复图幅（{}）",
                dup_skipped.len(),
                dup_skipped
                    .iter()
                    .map(|(dup, keep)| format!(
                        "「{}」与「{}」同楼栋/楼层或同名拷贝，只算后者",
                        self.sheet_scopes[*dup].name, self.sheet_scopes[*keep].name
                    ))
                    .collect::<Vec<_>>()
                    .join("、")
            )
        };
        // 至少一幅层高齐全才记撤销快照（全批一次撤销）
        let any_ready = keep_indices.iter().any(|&i| {
            self.sheet_scopes[i]
                .storey_height_m
                .is_some_and(|h| h.is_finite() && h > 0.0)
        });
        if any_ready {
            self.push_undo();
        }
        let assignments: Vec<LayerAssignment> = self.effective_assignments();
        let mut done: Vec<String> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        let (mut total_items, mut total_wall_vol) = (0usize, 0.0f64);
        for &i in &keep_indices {
            let scope_name = self.sheet_scopes[i].name.clone();
            let Some((scoped, _)) = self.scoped_cad_for(Some(i)) else {
                skipped.push(format!("「{scope_name}」图纸不可用"));
                continue;
            };
            let mut cands = detect_geometry_candidates_assigned(&scoped, &assignments);
            cands.sort_by(|a: &GeoCandidate, b: &GeoCandidate| {
                b.confidence
                    .partial_cmp(&a.confidence)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            let checked = self.default_geo_checked(&cands);
            let selected: Vec<GeoCandidate> = cands
                .iter()
                .zip(checked.iter())
                .filter(|&(_, &c)| c)
                .map(|(c, _)| c.clone())
                .collect();
            let outcome = self.generate_auto_rows_for_scope(Some(i), &selected, false, false);
            if outcome.generated {
                total_items += outcome.item_count;
                total_wall_vol += outcome.wall_volume_m3;
                done.push(format!(
                    "「{scope_name}」{}项/墙{:.2}m³",
                    outcome.item_count, outcome.wall_volume_m3
                ));
            } else {
                skipped.push(outcome.status);
            }
        }
        self.sync_sheet_scopes_into_doc();
        if !done.is_empty() {
            self.is_dirty = true;
            self.tab = WorkspaceTab::TreeTable;
            self.recalc_cache();
            if let Some(start) = self.selected_row_idx {
                self.load_row_into_draft(start);
            }
        }
        self.show_auto_result(format!(
            "计算全部平面图幅：生成 {}/{} 幅（共{total_items}项、墙体积{total_wall_vol:.2}m³）{}{}{}{}{dup_note}",
            done.len(),
            plan_indices.len(),
            if done.is_empty() {
                String::new()
            } else {
                format!("；逐幅：{}", done.join("、"))
            },
            if excluded_n + unknown_n > 0 {
                format!(
                    "；跳过排除幅{excluded_n}幅{}",
                    if unknown_n > 0 {
                        format!("、未知幅{unknown_n}幅（逐幅核对后单幅算）")
                    } else {
                        String::new()
                    }
                )
            } else {
                String::new()
            },
            if skipped.is_empty() {
                String::new()
            } else {
                format!("；未生成：{}", skipped.join("；"))
            },
            if storey_note.is_empty() {
                String::new()
            } else {
                format!("；{storey_note}")
            }
        ));
    }

    /// beta.29 A1 确认整图层高：把当前整图层高（工程参数或
    /// 默认 3.0）记为已确认；参数缺失时同时补建参数「层高」，
    /// 使生成公式引用参数而非静默字面量。改参数值后确认失效
    /// （手改参数本身视为确认，见 EditProjectParam）。
    fn confirm_whole_storey_height(&mut self) {
        let (h, from_param) = self.whole_storey_height();
        if !from_param {
            let param = ProjectParameter::new("层高", h, "m")
                .with_group("建筑")
                .with_note("整图层高经用户确认（默认值），请按实际核对");
            if self.doc.upsert_parameter(param).is_ok() {
                self.is_dirty = true;
                self.refresh_param_drafts();
            }
        }
        self.whole_storey_confirmed_m = Some(h);
        self.status_text = format!(
            "整图层高{h}m已确认{}，可点「自动算量」按整图生成；改工程参数「层高」后以新值为准",
            if from_param {
                "（工程参数「层高」）"
            } else {
                "（已补建工程参数「层高」）"
            }
        );
    }
    fn cad_scale_len(&self) -> f64 {
        // beta.3: 以图纸 scale（$INSUNITS/推断/手动）为准，旧 mm/m 开关仅作无图纸时回退
        match &self.cad_doc {
            Some(cad) if cad.scale.is_finite() && cad.scale > 0.0 => cad.scale,
            _ => {
                if self.cad_mm_to_m {
                    0.001
                } else {
                    1.0
                }
            }
        }
    }

    /// 重导时按旧量测标签在新图纸上重算数值；无法对应时返回 None（保留旧值，不报差异）
    fn recompute_measurement_on(&self, cad: &CadDocument, meas: &MeasurementRecord) -> Option<f64> {
        let scale = if cad.scale.is_finite() && cad.scale > 0.0 {
            cad.scale
        } else {
            0.001
        };
        let label = &meas.label;
        // 闭合#N / 面积|周长
        if let Some(no) = label
            .split("闭合#")
            .nth(1)
            .and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|t| t.parse::<usize>().ok())
        {
            if let Some(r) = closed_region_refs(cad)
                .into_iter()
                .find(|r| r.number == no && r.layer == meas.layer)
            {
                return Some(if label.contains("周长") {
                    r.perimeter_raw * scale
                } else {
                    r.area_raw * scale * scale
                });
            }
            return None;
        }
        // 图块[name]
        if let Some(rest) = label.split("图块[").nth(1) {
            if let Some(name) = rest.split(']').next() {
                let empty = HashSet::new();
                return count_blocks(cad, &empty)
                    .into_iter()
                    .find(|b| b.layer == meas.layer && b.name == name)
                    .map(|b| b.count as f64);
            }
        }
        // 构件汇总标签：按图层类别找汇总，再按后缀选字段
        if label.contains("汇总") {
            let cat = classify_layer_category(&meas.layer);
            if let Some(sum) = category_summaries(cad, scale)
                .into_iter()
                .find(|c| c.category == cat)
            {
                if label.contains("周长合计") {
                    return Some(sum.closed_perimeter_m);
                }
                if label.contains("个数") {
                    return Some(match cat {
                        ComponentCategory::Column => (sum.region_count + sum.block_count) as f64,
                        ComponentCategory::DoorWindow => {
                            (sum.block_count + sum.region_count) as f64
                        }
                        _ => sum.region_count as f64,
                    });
                }
                if label.contains("面积") || label.contains("截面") {
                    return Some(sum.closed_area_m2);
                }
                if label.contains("总长") {
                    return Some(sum.total_length_m);
                }
            }
            return None;
        }
        // 图层线长
        if label.contains("线长") {
            return cad
                .layers
                .get(&meas.layer)
                .map(|l| l.total_length_raw * scale);
        }
        None
    }
}

impl Component for GcspApp {
    type Input = ();
    type Message = AppMsg;

    fn create(_input: &(), context: &ComponentContext<Self>) -> Self {
        let settings = tray::load_settings();
        context.spawn_background(|_| {
            std::thread::sleep(Duration::from_millis(500));
            AppMsg::InitTray
        });
        Self::schedule_drag_poll(context, false, settings.drag_preview_line, (0.0, 0.0));
        let mut app = Self {
            settings,
            show_settings: false,
            show_detail_rail: true,
            show_tree_menu: false,
            fx_expanded: false,
            plaster_include_beam_side: false,
            cad_search: String::new(),
            show_unmapped_blocks: false,
            diag_unsupported_open: false,
            template_help_open: false,
            show_new_proj_bar: false,
            show_new_menu: false,
            show_open_menu: false,
            show_wizard_drawer: false,
            cad_stale_from: None,
            scope_meta_cache: std::cell::RefCell::new((String::new(), Vec::new(), Vec::new())),
            new_proj_name: "新建工程项目".into(),
            new_proj_divs: [true, true, true, true, true, false, true, true, true],
            active_drag_edge: 0,
            tab: WorkspaceTab::TreeTable,
            // beta.31 C4 默认空白工程；示例只从「打开示例」进入
            doc: blank_project_doc(),
            edit_session: None,
            last_edit_snapshot: None,
            edit_field: 0,
            show_more_buttons: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            is_dirty: false,
            cached_evals: Vec::new(),
            cached_summary_entries: Vec::new(),
            summary_page: 0,
            selected_row_idx: None,
            focus_group_idx: None,
            focus_only: false,
            current_file: None,
            pending_unsaved: None,
            last_autosave_hash: 0,
            last_autosave_at: None,
            draft: DraftRow::default(),
            row_search: String::new(),
            row_status_filter: RowStatusFilter::All,
            check_issues: Vec::new(),
            check_ran: false,
            status_text: format!(
                "v{} · 空白工程：导入图纸自动算量，或顶部「打开 ▾」→「打开示例」看示例",
                env!("CARGO_PKG_VERSION")
            ),
            wizard_spec: Specialty::Civil,
            wizard_kind: WizardKind::PitEarthwork,
            wizard_vals: Default::default(),
            wizard_preview: String::new(),
            active_drawing_idx: None,
            cad_doc: None,
            cad_mm_to_m: true,
            cad_highlight_layer: None,
            cad_highlight_segment: None,
            seg_manual_w_input: String::new(),
            seg_manual_h_input: String::new(),
            seg_manual_m3_input: String::new(),
            seg_manual_note_input: String::new(),
            seg_manual_type: 2,
            seg_edit_expanded: false,
            seg_cred_expanded: false,
            seg_manual_source_input: String::new(),
            seg_height_input: String::new(),
            seg_thickness_input: String::new(),
            pick_wall_cache: None,
            picked_wall: None,
            pick_wall_height_input: String::new(),
            pick_wall_thickness_input: String::new(),
            seg_edit_key: None,
            cad_focus_bounds: None,
            cad_selected_region: None,
            cad_canvas_w: 0.0, // beta.36 0=填满画布列
            cad_zoom: 1.0,
            cad_pan_x: 0.0,
            cad_pan_y: 0.0,
            cad_frames: [None, None],
            cad_frame_front: 0,
            cad_frame_pending_open: None,
            cad_frame_view_valid: false,
            cad_render_view: (1.0, (0.0, 0.0)),
            cad_render_seq: 0,
            cad_category_filter: None,
            cad_drag: None,
            cad_last_render: None,
            cad_render_pending: false,
            cad_hover: None,
            cad_middle_drag: None,
            cad_zoom_settle_at: None,
            cad_middle_active_until: None,
            cad_last_middle_move: None,
            cad_last_drag_preview_at: None,
            cad_render_inflight: None,
            cad_view_version: 0,
            cad_render_version: 0,
            cad_canvas_origin: None,
            cad_last_middle_press: None,
            cad_tool: CadTool::Pick,
            cad_measure_first: None,
            cad_pending: None,
            cad_excluded_blocks: HashSet::new(),
            cad_snap_text: String::new(),
            cad_last_snap_check: None,
            cad_uncertain_cache: Vec::new(),
            cad_block_counts_cache: Vec::new(),
            cad_unclaimed_cache: HashSet::new(),
            diff_report: Vec::new(),
            diff_held: Vec::new(),
            col_drag: None,
            col_hover: None,
            show_all_sheets: false,
            selected_folder_id: None,
            tree_collapsed: HashSet::new(),
            tree_rename: None,
            tree_last_click: None,
            check_panel_hidden: false,
            selected_const_idx: None,
            cell_sel: None,
            cell_seed2: None,
            fill_drag: None,
            table_visible_cache: std::cell::RefCell::new(Vec::new()),
            auto_result: None,
            auto_preview: None,
            pending_ignored_groups: HashSet::new(),
            dw_height_overrides: HashMap::new(),
            dw_height_inputs: HashMap::new(),
            tie_overrides: HashMap::new(),
            tie_inputs: HashMap::new(),
            ignore_zones: Vec::new(),
            sidebar_collapsed: false,
            show_params: false,
            param_value_drafts: Vec::new(),
            rebar_annotations: Vec::new(),
            rebar_checked: Vec::new(),
            rebar_scanned_for: None,
            rebar_selected: None,
            geo_candidates: Vec::new(),
            geo_checked: Vec::new(),
            geo_feedback: load_geo_feedback(),
            geo_feedback_marks: Vec::new(),
            geo_scanned_for: None,
            geo_selected: None,
            layer_assignments: Vec::new(),
            show_layer_assign: false,
            table_page: 0,
            drag_preview: None,
            client_size_dip: (0.0, 0.0),
            cad_hover_region: None,
            cad_last_hover_check: None,
            cad_hover_marker: None,
            show_all_marker_badges: false,
            scan_pdf_notice: None,
            calib_active: false,
            calib_first: None,
            calib_raw_dist: None,
            calib_meters_input: String::new(),
            manual_scale_input: String::new(),
            cad_poly_pts: Vec::new(),
            sheet_scopes: Vec::new(),
            active_scope: None,
            scope_floor_input: String::new(),
            scope_height_input: String::new(),
            scope_floor_count_input: String::new(),
            whole_storey_confirmed_m: None,
            storey_prefill_note: String::new(),
            storey_prefilled_heights: HashMap::new(),
            scope_drag_start: None,
            review_coloring: true,
            cad_side_tab: CadSideTab::Layers,
            diag_expanded: false,
            cad_help_expanded: false,
            show_mapping: false,
            expanded_region_layers: HashSet::new(),
            cad_step_override: None,
            sheet_kinds_cache: Vec::new(),
            geo_expanded_groups: HashSet::new(),
            geo_group_visible: HashMap::new(),
            rebar_expanded_groups: HashSet::new(),
            rebar_group_visible: HashMap::new(),
        };
        app.recalc_cache();
        app.refresh_param_drafts();
        app.load_wizard_defaults(WizardKind::PitEarthwork);
        app
    }

    fn update(&mut self, message: AppMsg, context: &ComponentContext<Self>) {
        // v1.2.0: 拖拽轮询/初始化不触发自动保存序列化，避免高频写盘检查
        let skip_autosave = matches!(
            message,
            AppMsg::DragPollTick(_)
                | AppMsg::InitTray
                | AppMsg::CadPointerMoved(..)
                | AppMsg::CadPointerPressed(..)
                // beta.31 列宽拖拽/悬停同理：不触发自动保存序列化
                // （旧版每条移动都走 write_autosave_draft 检查，
                // 到 2s 节流点时还会整工程序列化，拖拽中途卡顿）
                | AppMsg::ColDragPressed(_)
                | AppMsg::ColDragMoved(..)
                | AppMsg::ColDragReleased(_)
                | AppMsg::ColDragExited
                | AppMsg::ColDragCoalesced
                // beta.7 填充柄拖拽预览同理不触发自动保存序列化
                | AppMsg::FillDragStart(_)
                | AppMsg::FillDragMoved(_)
                | AppMsg::FillDragCoalesced
        );
        // 评审顺序4：右栏页签自动跟随（新结果/新待确认不被藏在别的页签里）
        let prev_pending = self.cad_pending.is_some();
        let prev_assign = self.show_layer_assign;
        let prev_geo = self.geo_scanned_for.clone();
        let prev_rebar = self.rebar_scanned_for.clone();
        let prev_diff = !self.diff_report.is_empty();
        let prev_sel = self.cad_selected_region.clone();
        let prev_tab = self.tab;
        let prev_side = self.cad_side_tab;
        let is_canvas_pick = matches!(
            message,
            AppMsg::CadCanvasClicked(..) | AppMsg::CadPointerReleased(..)
        );
        if matches!(
            message,
            AppMsg::AddCalcSheet
                | AppMsg::AddCalcFolder
                | AppMsg::DuplicateCalcSheet
                | AppMsg::DeleteCalcSheet
                | AppMsg::BeginTreeRename
                | AppMsg::MoveTreeNodeInto
                | AppMsg::DeleteCalcFolder
                | AppMsg::TreeMoveSibling(_)
                | AppMsg::PickExportXlsx(_)
                | AppMsg::PickExportPdf(_)
        ) {
            self.show_tree_menu = false;
        }
        if self.show_more_buttons
            && matches!(
                message,
                AppMsg::RunFormulaCheck
                    | AppMsg::VerifyCurrentDivision
                    | AppMsg::ToggleParamsPanel
                    | AppMsg::PromoteLevel
                    | AppMsg::DemoteLevel
                    | AppMsg::ExpandAllGroups(_)
                    | AppMsg::ToggleFocusOnly
                    | AppMsg::AppendFormulaToken(_)
                    | AppMsg::SaveCurrentFormulaAsTemplate
            )
        {
            self.show_more_buttons = false;
        }
        match message {
            AppMsg::InitTray => {
                tray::install_tray_hook_on_ui();
                tray::sync_native_theme(self.settings.is_dark, false);
                tray::sync_layout_snapshot(&self.settings, self.sub_bar_height());
            }
            AppMsg::DragPollTick(tick) => {
                // 纯布局消息，绝不 recalc/汇总/画布重绘/自动保存。
                // beta.9 拖拽预览线（默认开）：拖动中 settings 布局字段
                // 冻结不重排，只把目标值存 drag_preview 供状态栏显示
                // 目标数值+分隔条高亮（预览线），松手 finished 才应用
                // 布局并落盘+同步快照；关闭预览线时为 beta.8 节流实时
                // 跟随（拖动中即应用布局字段）。
                let mut fast = tick.active_mode != 0;
                // beta.10 填充松手提交（轮询）：预览整树重建丢指针
                // 捕获不再中断；表内/表外松手都按预览行数写入，
                // 只有 Esc 取消。状态栏由 apply_fill 明示已填充N行。
                if self.fill_drag.is_some() {
                    fast = true;
                    if let Some((fy, lbtn)) = tick.fill_cursor {
                        if lbtn {
                            if fy > 0.0 {
                                self.update(AppMsg::FillDragMoved(fy), context);
                            }
                        } else if let Some((start_y, stored)) = self.fill_drag.take() {
                            tray::set_fill_drag_active(false);
                            let count = if fy > 0.0 {
                                self.fill_count_for_dy(fy - start_y).max(stored)
                            } else {
                                stored
                            };
                            if count > 0 {
                                self.apply_fill(count);
                            }
                        }
                    }
                } else if tray::fill_drag_active() {
                    tray::set_fill_drag_active(false);
                }
                if self.active_drag_edge != tick.active_mode {
                    self.active_drag_edge = tick.active_mode;
                }
                if let Some((lw, rw, pct, dh, finished)) = tick.changed {
                    if finished || !self.settings.drag_preview_line {
                        self.settings.left_width = lw;
                        self.settings.right_width = rw;
                        self.settings.left_tree_pct = pct;
                        self.settings.detail_height = dh;
                        self.drag_preview = None;
                        if finished {
                            tray::save_settings(&self.settings);
                            tray::sync_layout_snapshot(&self.settings, self.sub_bar_height());
                        }
                    } else {
                        // 状态栏预览线文本节流 50ms：逐帧改文本触发
                        // 整树 diff/状态栏重排，是拖拽闪烁源之一；
                        // 松手 finished 上面分支即时应用不受节流。
                        let due = self
                            .cad_last_drag_preview_at
                            .map(|t| t.elapsed() >= Duration::from_millis(50))
                            .unwrap_or(true);
                        if due {
                            self.cad_last_drag_preview_at = Some(Instant::now());
                            self.drag_preview = Some((tick.active_mode, lw, rw, pct, dh));
                        }
                    }
                    fast = !finished;
                } else if tick.active_mode == 0 && self.drag_preview.is_some() {
                    // 拖拽中窗口失焦等使采样复位（无 finished）：丢弃预览
                    // 目标，并把 tray 布局快照同步回冻结的 settings，
                    // 避免下次拖拽命中位置与画面不一致。
                    self.drag_preview = None;
                    tray::sync_layout_snapshot(&self.settings, self.sub_bar_height());
                }
                if tick.client_w_dip > 0.0
                    && ((tick.client_w_dip - self.client_size_dip.0).abs() >= 1.0
                        || (tick.client_h_dip - self.client_size_dip.1).abs() >= 1.0)
                {
                    let resized = (tick.client_w_dip - self.client_size_dip.0).abs() >= 8.0
                        || (tick.client_h_dip - self.client_size_dip.1).abs() >= 8.0;
                    self.client_size_dip = (tick.client_w_dip, tick.client_h_dip);
                    if resized && self.tab == WorkspaceTab::Cad && self.cad_doc.is_some() {
                        // beta.37 画布宽高比随窗口变，停稳后按新
                        // 宽高比重渲，旧帧不被拉伸变形
                        self.cad_view_changed_settle();
                    }
                }
                // 钩子重试安装：启动时窗口未就绪也不永久失效；
                // beta.6 全部装好后停重试（不再每 tick 调用）
                if !tray::hooks_all_installed() {
                    tray::install_tray_hook_on_ui();
                }
                // beta.26 竞态治理：先应用本帧输入（中键/滚轮/键盘
                // 登记视图版本），再处理渲染完成/停稳。旧顺序先
                // 换帧清变换、再应用同帧输入，图像先跳回旧位置
                // 一帧再被拉走；先停稳渲染、再应用同帧滚轮则刚
                // 启动的渲染立即过期，双渲染双换帧。
                if let Some((dx, dy, _)) = tick.middle_pan {
                    if self.tab == WorkspaceTab::Cad && self.cad_doc.is_some() {
                        // 与 WinUI 中键指针路去重：近期 WinUI 已报
                        // 移动时 tray 增量是同一拖拽的重复报告，
                        // 只刷新活跃窗口不叠加平移。
                        let winui_active = self.cad_middle_drag.is_some()
                            && self
                                .cad_last_middle_move
                                .map(|t| t.elapsed() < Duration::from_millis(120))
                                .unwrap_or(false);
                        self.cad_middle_active_until =
                            Some(Instant::now() + Duration::from_millis(CAD_MIDDLE_ACTIVE_MS));
                        if !winui_active && (dx != 0.0 || dy != 0.0) {
                            // 与左键拖拽同一换算，位图仿射与逻辑
                            // pan 恒一致，松手换帧不跳回
                            self.cad_drag_pan(dx, dy);
                        }
                    }
                }
                if let Some((delta, cx, cy)) = tick.wheel {
                    if self.tab == WorkspaceTab::Cad && self.cad_doc.is_some() {
                        self.cad_wheel_zoom(delta, cx, cy);
                    }
                }
                // beta.19：光标在画布内时钩子截获的键盘快捷键（不用先点画布）
                if let Some(vk) = tick.key {
                    // beta.32 Ctrl+S/Z/Y（tray 编码 vk+0x10000）
                    if vk >= 0x10000 {
                        match vk - 0x10000 {
                            0x53 => self.update(AppMsg::SaveProject, context),
                            0x5A => self.update(AppMsg::Undo, context),
                            0x59 => self.update(AppMsg::Redo, context),
                            _ => {}
                        }
                    } else if self.tab == WorkspaceTab::Cad && self.cad_doc.is_some() {
                        if let Some(action) = cad_key_action_from_vk(vk) {
                            self.apply_cad_key(action);
                        }
                    }
                }
                // 后台渲染完成：过期/被取代帧丢弃，新帧进后缓冲预解码
                self.poll_cad_render_result();
                // 后帧 ImageOpened 超时兜底翻帧
                if let Some(seq) = self.cad_frame_pending_open {
                    let back = 1 - self.cad_frame_front;
                    let overdue = self.cad_frames[back]
                        .as_ref()
                        .map(|f| {
                            f.seq == seq
                                && f.staged_at.elapsed()
                                    >= Duration::from_millis(CAD_FRAME_OPEN_TIMEOUT_MS)
                        })
                        .unwrap_or(false);
                    if overdue {
                        self.promote_cad_frame(seq);
                    }
                }
                if self
                    .cad_zoom_settle_at
                    .map(|t| Instant::now() >= t)
                    .unwrap_or(false)
                {
                    self.cad_zoom_settle_at = None;
                }
                // 停稳/松手后单次补渲：pending 且已不交互才渲染
                // （滚轮停稳、中键活跃窗口过期、内容变更积压共用）
                if self.cad_render_pending
                    && !self.cad_interacting()
                    && self.cad_render_inflight.is_none()
                {
                    self.rerender_cad_preview();
                }
                // 唤醒时刻取最近者：滚轮停稳 / 中键活跃过期 /
                // 后帧翻帧超时，保证无新输入也能完成补渲与翻帧
                let now = Instant::now();
                let settle_in = [
                    self.cad_zoom_settle_at,
                    self.cad_middle_active_until,
                    self.cad_frame_pending_open.and_then(|seq| {
                        let back = 1 - self.cad_frame_front;
                        self.cad_frames[back].as_ref().and_then(|f| {
                            (f.seq == seq).then(|| {
                                f.staged_at + Duration::from_millis(CAD_FRAME_OPEN_TIMEOUT_MS)
                            })
                        })
                    }),
                ]
                .into_iter()
                .flatten()
                .map(|t| t.saturating_duration_since(now))
                .min();
                Self::schedule_drag_poll_settle(
                    context,
                    fast,
                    self.settings.drag_preview_line,
                    self.client_size_dip,
                    settle_in,
                    self.tab == WorkspaceTab::Cad && self.cad_doc.is_some(),
                );
            }
            AppMsg::ToggleSettingsPanel => {
                self.show_settings = !self.show_settings;
                self.show_mapping = false;
                self.show_wizard_drawer = false;
                self.show_new_menu = false;
                self.show_open_menu = false;
                self.show_new_proj_bar = false;
                tray::sync_layout_snapshot(&self.settings, self.sub_bar_height());
            }
            AppMsg::ToggleNewMenu => {
                self.show_new_menu = !self.show_new_menu;
                self.show_open_menu = false;
                self.show_settings = false;
            }
            AppMsg::ToggleOpenMenu => {
                self.show_open_menu = !self.show_open_menu;
                self.show_new_menu = false;
                self.show_settings = false;
            }
            AppMsg::VerifyCurrentDivision => {
                self.push_undo();
                let n = self.verify_current_division();
                self.status_text = if n > 0 {
                    format!("本分部已全部标为已核对（{n} 行；错误/锁定/人工覆盖行保留原状态）")
                } else {
                    "本分部无待核对行可标（或未选中分部行）".into()
                };
            }
            AppMsg::LocateRowSource(idx) => {
                self.selected_row_idx = Some(idx);
                self.load_row_into_draft(idx);
                if !self.locate_row_source_in_drawing(idx) {
                    self.status_text = "该行无图纸来源（仅公式/手动行），无法跳到图上墙段".into();
                }
            }
            AppMsg::CadFitAdapt => {
                self.cad_fit_adapt();
            }
            AppMsg::ToggleNewProjBar => {
                self.show_new_proj_bar = !self.show_new_proj_bar;
                self.show_new_menu = false;
                self.show_open_menu = false;
                self.show_settings = false;
                tray::sync_layout_snapshot(&self.settings, self.sub_bar_height());
            }
            AppMsg::ToggleMinimizeToTray => {
                self.settings.minimize_to_tray = !self.settings.minimize_to_tray;
                tray::save_settings(&self.settings);
            }
            AppMsg::ToggleDarkTheme => {
                // 先同步原生窗口主题再翻转调色板，避免切换瞬间闪白帧
                tray::sync_native_theme(!self.settings.is_dark, true);
                self.settings.is_dark = !self.settings.is_dark;
                tray::save_settings(&self.settings);
                // 冻结帧约 150ms 后解锁，此时新主题整树已重建绘制
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(300)); // beta.33 冻结至新主题整树绘制后
                    tray::unfreeze_frame();
                });
            }
            AppMsg::ToggleWizardPanel => {
                // beta.34 覆盖式抽屉（同设置弹窗），不挤压表格
                self.show_wizard_drawer = !self.show_wizard_drawer;
                self.settings.show_wizard = self.show_wizard_drawer;
                if self.show_wizard_drawer {
                    self.show_settings = false;
                    self.show_mapping = false;
                }
                tray::save_settings(&self.settings);
                tray::sync_layout_snapshot(&self.settings, self.sub_bar_height());
            }
            AppMsg::ToggleConstants => {
                self.settings.show_constants = !self.settings.show_constants;
                tray::save_settings(&self.settings);
                if self.is_narrow() && self.settings.show_constants {
                    self.status_text =
                        "窄屏模式：常用常量区已自动折叠（设置已保留，拉宽窗口后自动恢复显示）"
                            .into();
                }
            }
            AppMsg::ToggleDragPreviewLine => {
                self.settings.drag_preview_line = !self.settings.drag_preview_line;
                self.drag_preview = None;
                tray::save_settings(&self.settings);
                self.status_text = if self.settings.drag_preview_line {
                    "拖拽预览线已开：拖分隔条时内容区冻结，只显示预览线目标值，松手应用".into()
                } else {
                    "拖拽预览线已关：拖分隔条时布局实时跟随".into()
                };
            }
            AppMsg::CancelDiscardPending => {
                self.pending_unsaved = None;
                self.status_text = "已取消，未保存内容保留（草稿已自动保存）".into();
            }
            AppMsg::ConfirmDiscardPending => {
                // 保留 pending 标记重入目标动作，目标 arm 见 pending==自身即放行并清掉
                match self.pending_unsaved {
                    Some(PendingUnsavedAction::CreateProject) => {
                        self.update(AppMsg::ConfirmCreateProject, context)
                    }
                    Some(PendingUnsavedAction::OpenProject) => {
                        self.update(AppMsg::PickOpenProject, context)
                    }
                    Some(PendingUnsavedAction::BlankProject) => {
                        self.update(AppMsg::NewBlankProject, context)
                    }
                    Some(PendingUnsavedAction::SampleProject) => {
                        self.update(AppMsg::OpenSampleProject, context)
                    }
                    None => {}
                }
            }
            AppMsg::ResetPanelSizes => {
                self.settings = AppSettings {
                    minimize_to_tray: self.settings.minimize_to_tray,
                    is_dark: self.settings.is_dark,
                    show_wizard: self.settings.show_wizard,
                    drag_preview_line: self.settings.drag_preview_line,
                    ..Default::default()
                };
                tray::save_settings(&self.settings);
                tray::sync_layout_snapshot(&self.settings, self.sub_bar_height());
            }
            // 步进按钮点击才发一条消息：应用目标值并立即落盘（无滑块高频回调）
            AppMsg::SetRowHeight(h) => {
                // 行高下限：再小文字/编辑框会被压缩溢出重叠（视频问题）
                self.settings.row_height = h.clamp(MIN_ROW_H, MAX_ROW_H);
                tray::save_settings(&self.settings);
            }
            AppMsg::SwitchTab(t) => {
                self.show_settings = false;
                self.show_mapping = false;
                self.show_wizard_drawer = false;
                self.show_new_menu = false;
                self.show_open_menu = false;
                self.tab = t;
                // 进入汇总导出页时跑一次公式检查（结果页展示），不随渲染重算
                if t == WorkspaceTab::Summary {
                    self.run_formula_check();
                }
                // 切到图纸算量时自动收起右侧公式模板，把最大画布空间留给图纸！
                if t == WorkspaceTab::Cad && self.settings.show_wizard {
                    self.settings.show_wizard = false;
                    self.show_wizard_drawer = false;
                    tray::sync_layout_snapshot(&self.settings, self.sub_bar_height());
                }
            }
            AppMsg::SetDecimals(e, t) => {
                self.doc.expr_decimals = e;
                self.doc.total_decimals = t;
                self.is_dirty = true;
                self.recalc_cache();
                self.refresh_wizard_preview();
                self.status_text = format!("精度已设为保留 {t} 位小数");
            }

            AppMsg::Undo => {
                self.edit_session = None;
                self.fill_drag = None;
                if let Some(prev) = self.undo_stack.pop() {
                    self.redo_stack.push(self.doc.clone());
                    self.doc = prev;
                    self.is_dirty = true;
                    if let Some(i) = self.active_drawing_idx {
                        if i >= self.doc.drawings.len() {
                            self.cad_doc = None;
                            self.active_drawing_idx = None;
                        }
                    }
                    // 分幅工作副本与撤销后的 doc 对齐，避免保存时覆盖回去
                    self.restore_sheet_scopes_from_doc();
                    self.recalc_cache();
                    if let Some(i) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                        self.load_row_into_draft(i);
                    }
                    self.status_text = format!(
                        "已撤销一步（还可撤销 {} 步，Ctrl+Z 继续逐步回退）",
                        self.undo_stack.len()
                    );
                } else {
                    self.status_text = "没有可撤销的操作".into();
                }
            }
            AppMsg::Redo => {
                self.edit_session = None;
                self.fill_drag = None;
                if let Some(next) = self.redo_stack.pop() {
                    self.undo_stack.push(self.doc.clone());
                    self.doc = next;
                    self.is_dirty = true;
                    self.restore_sheet_scopes_from_doc();
                    self.recalc_cache();
                    if let Some(i) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                        self.load_row_into_draft(i);
                    }
                    self.status_text =
                        format!("已重做一步（还可重做 {} 步）", self.redo_stack.len());
                } else {
                    self.status_text = "没有可重做的操作".into();
                }
            }

            AppMsg::EditNewProjName(s) => self.new_proj_name = s,
            AppMsg::ToggleNewDiv(i) => {
                if i < 9 {
                    self.new_proj_divs[i] = !self.new_proj_divs[i];
                }
            }
            AppMsg::ApplyNewPreset(flags) => {
                self.new_proj_divs = flags;
            }
            AppMsg::ConfirmCreateProject => {
                // v1.2.0: 未保存拦截——先提示确认，二次确认（ConfirmDiscardPending 置空 pending 后重入）才真正新建
                if self.is_dirty
                    && self.pending_unsaved != Some(PendingUnsavedAction::CreateProject)
                {
                    self.pending_unsaved = Some(PendingUnsavedAction::CreateProject);
                    self.write_autosave_draft();
                    self.status_text = format!(
                        "⚠ 当前工程有未保存修改！草稿已自动保存到 {}。请在顶部确认条选择「放弃未保存并继续」或「取消」，或先点保存。",
                        Self::autosave_draft_path().display()
                    );
                } else {
                    self.pending_unsaved = None;
                    self.push_undo();
                    let div_cnt = self.new_proj_divs.iter().filter(|&&b| b).count();
                    self.doc = build_custom_project(
                        self.new_proj_name.clone(),
                        self.new_proj_divs,
                        self.doc.expr_decimals,
                        self.doc.total_decimals,
                    );
                    self.selected_row_idx = if self.doc.rows.len() > 1 {
                        Some(1)
                    } else {
                        Some(0)
                    };
                    self.focus_group_idx = None;
                    self.focus_only = false;
                    self.current_file = None;
                    self.active_drawing_idx = None;
                    self.cad_doc = None;
                    self.restore_sheet_scopes_from_doc();
                    self.cad_highlight_layer = None;
                    self.cad_focus_bounds = None;
                    self.cad_selected_region = None;
                    self.cad_focus_bounds = None;
                    self.cad_selected_region = None;
                    self.check_issues.clear();
                    self.check_ran = false;
                    self.diff_report.clear();
                    self.diff_held.clear();
                    self.cad_pending = None;
                    self.cad_measure_first = None;
                    self.cad_excluded_blocks.clear();
                    self.cad_uncertain_cache.clear();
                    self.cad_block_counts_cache.clear();
                    self.show_new_proj_bar = false;
                    self.is_dirty = true;
                    self.recalc_cache();
                    if let Some(i) = self.selected_row_idx {
                        self.load_row_into_draft(i);
                    }
                    self.tab = WorkspaceTab::TreeTable;
                    self.status_text = format!(
                        "已创建【{}】（含 {div_cnt} 个所选分部）",
                        self.doc.project_name
                    );
                }
            }
            // beta.31 C4 新建空白 / 打开示例：同新建走未保存拦截，
            // 确认条二次确认后重入（pending==自身即放行）
            AppMsg::NewBlankProject => {
                self.show_new_menu = false;
                self.show_open_menu = false;
                if self.is_dirty && self.pending_unsaved != Some(PendingUnsavedAction::BlankProject)
                {
                    self.pending_unsaved = Some(PendingUnsavedAction::BlankProject);
                    self.write_autosave_draft();
                    self.status_text = format!(
                        "⚠ 当前工程有未保存修改！草稿已自动保存到 {}。请在顶部确认条选择「放弃未保存并继续」或「取消」，或先点保存。",
                        Self::autosave_draft_path().display()
                    );
                } else {
                    self.pending_unsaved = None;
                    self.push_undo();
                    self.replace_project_doc(
                        blank_project_doc(),
                        "已新建空白工程：导入图纸自动算量，或点「+明细」手工录入".into(),
                    );
                }
            }
            AppMsg::OpenSampleProject => {
                self.show_new_menu = false;
                self.show_open_menu = false;
                if self.is_dirty
                    && self.pending_unsaved != Some(PendingUnsavedAction::SampleProject)
                {
                    self.pending_unsaved = Some(PendingUnsavedAction::SampleProject);
                    self.write_autosave_draft();
                    self.status_text = format!(
                        "⚠ 当前工程有未保存修改！草稿已自动保存到 {}。请在顶部确认条选择「放弃未保存并继续」或「取消」，或先点保存。",
                        Self::autosave_draft_path().display()
                    );
                } else {
                    self.pending_unsaved = None;
                    self.push_undo();
                    self.replace_project_doc(
                        ProjectDoc::default(),
                        "已打开示例工程（示例住宅楼）：改公式/参数看联动，正式算量请新建空白或导入图纸".into(),
                    );
                    // 示例默认选中首条明细，fx 栏直接可见代号公式
                    if self.doc.rows.len() > 2 {
                        self.selected_row_idx = Some(2);
                        self.load_row_into_draft(2);
                    }
                }
            }
            AppMsg::EditProjectName(s) => {
                self.doc.project_name = s;
                self.is_dirty = true;
            }
            AppMsg::PickOpenProject => {
                self.show_new_menu = false;
                self.show_open_menu = false;
                // v1.2.0: 未保存拦截（同新建）
                if self.is_dirty && self.pending_unsaved != Some(PendingUnsavedAction::OpenProject)
                {
                    self.pending_unsaved = Some(PendingUnsavedAction::OpenProject);
                    self.write_autosave_draft();
                    self.status_text = format!(
                        "⚠ 当前工程有未保存修改！草稿已自动保存到 {}。请在顶部确认条选择「放弃未保存并继续」或「取消」，或先点保存。",
                        Self::autosave_draft_path().display()
                    );
                } else {
                    self.pending_unsaved = None;
                    context.spawn_background(|_| {
                        let picked = rfd::FileDialog::new()
                            .set_title("打开松鼠算量工程文件")
                            .add_filter("松鼠算量文件", &["gcsp", "json"])
                            .pick_file();
                        match picked {
                            Some(path) => match std::fs::read_to_string(&path) {
                                Ok(txt) => match ProjectDoc::from_json_str(&txt) {
                                    Ok(doc) => AppMsg::ProjectOpened(Ok((path, doc))),
                                    Err(e) => AppMsg::ProjectOpened(Err(e)),
                                },
                                Err(e) => AppMsg::ProjectOpened(Err(format!("读取失败: {e}"))),
                            },
                            None => AppMsg::ProjectOpened(Err("已取消打开".into())),
                        }
                    });
                }
            }
            AppMsg::ProjectOpened(Ok((path, doc))) => {
                self.doc = doc;
                self.undo_stack.clear();
                self.redo_stack.clear();
                self.is_dirty = false;
                self.clear_autosave_draft();
                self.check_issues.clear();
                self.check_ran = false;
                self.diff_report.clear();
                self.diff_held.clear();
                self.row_search.clear();
                self.row_status_filter = RowStatusFilter::All;
                self.cad_pending = None;
                self.cad_measure_first = None;
                self.cad_excluded_blocks.clear();
                self.cad_uncertain_cache.clear();
                self.cad_block_counts_cache.clear();
                self.focus_group_idx = None;
                self.focus_only = false;
                self.selected_row_idx = if self.doc.rows.is_empty() {
                    None
                } else {
                    Some(0)
                };
                self.recalc_cache();
                if let Some(i) = self.selected_row_idx {
                    self.load_row_into_draft(i);
                }
                // 关键 P0：打开 .gcsp 后自动恢复内嵌的 CAD 图纸与来源链接！
                self.cad_doc = None;
                self.active_drawing_idx = None;
                // 先清旧工程分幅，restore_drawing_at 再恢复该图纸分幅
                self.restore_sheet_scopes_from_doc();
                self.cad_highlight_layer = None;
                let drw_cnt = self.doc.drawings.len();
                let meas_cnt = self.doc.measurements.len();
                if drw_cnt > 0 {
                    self.restore_drawing_at(0);
                }
                self.current_file = Some(path.clone());
                self.tab = WorkspaceTab::TreeTable;
                self.status_text = format!(
                    "已打开: {}（恢复 {drw_cnt} 张图纸 / {meas_cnt} 条量测来源）",
                    path.display()
                );
            }
            AppMsg::ProjectOpened(Err(e)) => self.status_text = e,
            AppMsg::SaveProject => {
                self.persist_active_cad_into_doc();
                if let Some(path) = self.current_file.clone() {
                    if let Ok(json) = serde_json::to_string_pretty(&self.doc) {
                        match std::fs::write(&path, json) {
                            Ok(_) => {
                                self.is_dirty = false;
                                self.clear_autosave_draft();
                                self.status_text =
                                    format!("已保存（含图纸与来源链）: {}", path.display());
                            }
                            Err(e) => self.status_text = format!("保存失败: {e}"),
                        }
                    }
                } else {
                    self.update(AppMsg::PickSaveProject, context);
                }
            }
            AppMsg::PickSaveProject => {
                self.persist_active_cad_into_doc();
                let json = serde_json::to_string_pretty(&self.doc).unwrap_or_default();
                let default_fn = format!("{}.gcsp", self.doc.project_name);
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("保存松鼠算量工程文件")
                        .add_filter("松鼠算量文件", &["gcsp"])
                        .set_file_name(&default_fn)
                        .save_file();
                    match picked {
                        Some(path) => match std::fs::write(&path, json) {
                            Ok(_) => AppMsg::ProjectSaved(Ok(path)),
                            Err(e) => AppMsg::ProjectSaved(Err(format!("保存失败: {e}"))),
                        },
                        None => AppMsg::ProjectSaved(Err("已取消保存".into())),
                    }
                });
            }
            AppMsg::ProjectSaved(Ok(path)) => {
                self.current_file = Some(path.clone());
                self.is_dirty = false;
                self.clear_autosave_draft();
                self.status_text = format!("已保存（含图纸与来源链）: {}", path.display());
            }
            AppMsg::ProjectSaved(Err(e)) => self.status_text = e,
            AppMsg::PickExportXlsx(current_only) => {
                let doc_clone = self.doc.clone();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导出 Excel 计算书")
                        .add_filter("Excel 工作簿", &["xlsx"])
                        .set_file_name(format!("{}.xlsx", doc_clone.project_name))
                        .save_file();
                    match picked {
                        Some(path) => match gcsp_export::export_to_xlsx_scoped(
                            &doc_clone,
                            &path,
                            if current_only {
                                Some(doc_clone.active_sheet_id.as_str())
                            } else {
                                None
                            },
                        ) {
                            Ok(_) => AppMsg::XlsxExported(Ok(path)),
                            Err(e) => AppMsg::XlsxExported(Err(e)),
                        },
                        None => AppMsg::XlsxExported(Err("已取消导出".into())),
                    }
                });
            }
            AppMsg::PickExportPdf(current_only) => {
                let doc_clone = self.doc.clone();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导出 PDF 计算书")
                        .add_filter("PDF 文档", &["pdf"])
                        .set_file_name(format!("{}-计算书.pdf", doc_clone.project_name))
                        .save_file();
                    match picked {
                        Some(path) => match gcsp_export::export_to_pdf_scoped(
                            &doc_clone,
                            &path,
                            if current_only {
                                Some(doc_clone.active_sheet_id.as_str())
                            } else {
                                None
                            },
                        ) {
                            Ok(_) => AppMsg::XlsxExported(Ok(path)),
                            Err(e) => AppMsg::XlsxExported(Err(e)),
                        },
                        None => AppMsg::XlsxExported(Err("已取消导出".into())),
                    }
                });
            }
            AppMsg::XlsxExported(Ok(path)) => {
                self.status_text = format!("已导出: {}", path.display())
            }
            AppMsg::XlsxExported(Err(e)) => self.status_text = e,

            AppMsg::SelectRow(idx) => {
                // beta.7 普通选行（点编号/工程量/来源/状态等不可
                // 填充区）清除单元格选中，填充柄不残留在旧行
                if self.cell_sel.map(|(r, _)| r) != Some(idx) {
                    self.cell_sel = None;
                    self.cell_seed2 = None;
                    self.fill_drag = None;
                }
                if idx < self.doc.rows.len() && self.selected_row_idx != Some(idx) {
                    self.selected_row_idx = Some(idx);
                    self.load_row_into_draft(idx);
                    // 表格窗口化：选中行所在页跟随（按可见行序估算）
                    let vis_before = self
                        .cached_evals
                        .iter()
                        .take(idx)
                        .filter(|e| e.visible)
                        .count();
                    self.table_page = vis_before / TABLE_PAGE_SIZE;
                }
            }
            AppMsg::ToggleGroupCollapse(idx) => {
                if let Some(r) = self.doc.rows.get_mut(idx) {
                    if r.kind == RowKind::Group {
                        r.collapsed = !r.collapsed;
                        self.recalc_cache();
                    }
                }
            }
            AppMsg::ExpandAllGroups(expand) => {
                for r in &mut self.doc.rows {
                    if r.kind == RowKind::Group {
                        r.collapsed = !expand;
                    }
                }
                self.recalc_cache();
            }
            AppMsg::FocusTreeBranch(opt_idx) => {
                self.focus_group_idx = opt_idx;
                if let Some(idx) = opt_idx {
                    self.selected_row_idx = Some(idx);
                    self.load_row_into_draft(idx);
                } else {
                    self.focus_only = false;
                }
                self.tab = WorkspaceTab::TreeTable;
            }
            AppMsg::ToggleFocusOnly => {
                if self.focus_group_idx.is_some() {
                    self.focus_only = !self.focus_only;
                }
            }
            // beta.9 左树（业内参考图）：项目根 > 文件夹(可嵌套)
            // > 计算表 > 分部；顶部小工具栏新建/排序，底部操作条
            // 重命名(原地编辑)/复制/删除/移入/导出。双击表名/
            // 文件夹名原地编辑：windows-reactor Button 无
            // DoubleTapped（仅 Border 有），用时间戳双击检测
            // （同画布中键双击先例），Enter/✓确认 Esc/✕取消。
            AppMsg::SelectCalcSheet(opt_id) => {
                self.commit_tree_rename_if_any();
                self.doc.ensure_sheets();
                self.focus_group_idx = None;
                self.focus_only = false;
                self.cell_sel = None;
                self.cell_seed2 = None;
                self.table_page = 0;
                match opt_id {
                    None => {
                        self.show_all_sheets = true;
                        self.selected_folder_id = None;
                        self.status_text = "全部工程总表：汇总所有计算表（不计行不进总量）".into();
                    }
                    Some(id) => {
                        if self.doc.sheets.iter().any(|sh| sh.id == id) {
                            let double = self.tree_double_click(&format!("sheet:{id}"));
                            self.doc.active_sheet_id = id.clone();
                            self.show_all_sheets = false;
                            self.selected_folder_id = None;
                            let first = self.doc.sheet_row_indices(&id).first().copied();
                            self.selected_row_idx = first;
                            if let Some(i) = first {
                                self.load_row_into_draft(i);
                            }
                            if double {
                                self.tree_rename =
                                    Some((false, id.clone(), self.doc.sheet_name(&id).to_string()));
                                self.status_text =
                                    "重命名计算表：改名后 Enter 确认，Esc 取消".into();
                            } else {
                                self.status_text = format!(
                                    "当前计算表：{}（自动生成/新增行进本表，双击改名）",
                                    self.doc.sheet_name(&id)
                                );
                            }
                        }
                    }
                }
                self.tab = WorkspaceTab::TreeTable;
                self.recalc_cache();
            }
            AppMsg::SelectCalcFolder(id) => {
                self.commit_tree_rename_if_any();
                self.doc.ensure_sheets();
                if self.doc.folders.iter().any(|f| f.id == id) {
                    let double = self.tree_double_click(&format!("folder:{id}"));
                    self.selected_folder_id = Some(id.clone());
                    if double {
                        self.tree_rename =
                            Some((true, id.clone(), self.doc.folder_name(&id).to_string()));
                        self.status_text = "重命名文件夹：改名后 Enter 确认，Esc 取消".into();
                    } else {
                        self.status_text = format!(
                            "已选文件夹「{}」：新建表/文件夹建在其下，底部可重命名/移入/删除（双击改名）",
                            self.doc.folder_name(&id)
                        );
                    }
                }
                self.tab = WorkspaceTab::TreeTable;
            }
            AppMsg::ToggleTreeNode(key) => {
                if !self.tree_collapsed.remove(&key) {
                    self.tree_collapsed.insert(key);
                }
            }
            AppMsg::TreeMoveSibling(delta) => {
                // 上移/下移同级顺序（Vec 序持久化）：选中文件夹
                // 动文件夹，否则动当前表
                self.doc.ensure_sheets();
                let snapshot = self.doc.clone();
                let moved = if let Some(fid) = self.selected_folder_id.clone() {
                    let name = self.doc.folder_name(&fid).to_string();
                    let ok = self.doc.move_folder_sibling(&fid, delta);
                    if ok {
                        self.status_text = format!(
                            "文件夹「{name}」已{}",
                            if delta < 0 { "上移" } else { "下移" }
                        );
                    }
                    ok
                } else {
                    let id = self.doc.active_sheet_id.clone();
                    let name = self.doc.sheet_name(&id).to_string();
                    let ok = self.doc.move_sheet_sibling(&id, delta);
                    if ok {
                        self.status_text = format!(
                            "计算表「{name}」已{}",
                            if delta < 0 { "上移" } else { "下移" }
                        );
                    }
                    ok
                };
                if moved {
                    self.undo_stack.push(snapshot);
                    if self.undo_stack.len() > 100 {
                        self.undo_stack.remove(0);
                    }
                    self.redo_stack.clear();
                }
                if !moved {
                    self.status_text = "已在同级首/尾，不能再移".into();
                } else {
                    self.is_dirty = true;
                    self.recalc_cache();
                }
            }
            AppMsg::AddCalcSheet => {
                self.commit_tree_rename_if_any();
                self.push_undo();
                // 选中文件夹时新表建在其下，否则与当前表同文件夹
                let folder = match &self.selected_folder_id {
                    Some(fid) => fid.clone(),
                    None => self
                        .doc
                        .sheets
                        .iter()
                        .find(|sh| sh.id == self.doc.active_sheet_id)
                        .map(|sh| sh.folder_id.clone())
                        .unwrap_or_default(),
                };
                let id = self.doc.add_sheet("", &folder);
                let mut grp = CalcRow::group(0, Specialty::Civil, "新建分部");
                grp.sheet_id = id.clone();
                self.doc.rows.push(grp);
                self.doc.active_sheet_id = id.clone();
                self.show_all_sheets = false;
                self.selected_folder_id = None;
                self.focus_group_idx = None;
                self.selected_row_idx = Some(self.doc.rows.len() - 1);
                self.tree_rename = Some((false, id.clone(), self.doc.sheet_name(&id).to_string()));
                self.status_text = "已新建计算表：原地改名后 Enter 确认（Ctrl+Z 可撤销）".into();
                self.recalc_cache();
            }
            AppMsg::AddCalcFolder => {
                self.commit_tree_rename_if_any();
                self.push_undo();
                // 选中文件夹时新建子文件夹（嵌套），否则顶层
                let parent = self.selected_folder_id.clone().unwrap_or_default();
                let id = self.doc.add_folder_in("", &parent);
                self.selected_folder_id = Some(id.clone());
                self.tree_collapsed.remove(&parent);
                self.tree_rename = Some((true, id.clone(), self.doc.folder_name(&id).to_string()));
                self.status_text = "已新建文件夹：原地改名后 Enter 确认（Ctrl+Z 可撤销）".into();
                self.recalc_cache();
            }
            AppMsg::DuplicateCalcSheet => {
                self.commit_tree_rename_if_any();
                self.push_undo();
                match self.doc.duplicate_sheet(&self.doc.active_sheet_id.clone()) {
                    Some(id) => {
                        self.doc.active_sheet_id = id.clone();
                        self.show_all_sheets = false;
                        self.selected_folder_id = None;
                        self.selected_row_idx = self.doc.sheet_row_indices(&id).first().copied();
                        self.status_text = format!(
                            "已复制整表：{}（引用代码已改唯一名，Ctrl+Z 可撤销）",
                            self.doc.sheet_name(&id)
                        );
                    }
                    None => self.status_text = "复制计算表失败".into(),
                }
                self.recalc_cache();
            }
            AppMsg::DeleteCalcSheet => {
                self.commit_tree_rename_if_any();
                if self.doc.sheets.len() <= 1 {
                    self.status_text = "只剩一张计算表，不能删除".into();
                } else {
                    self.push_undo();
                    let name = self
                        .doc
                        .sheet_name(&self.doc.active_sheet_id.clone())
                        .to_string();
                    if self.doc.delete_sheet(&self.doc.active_sheet_id.clone()) {
                        self.show_all_sheets = false;
                        self.selected_row_idx = self
                            .doc
                            .sheet_row_indices(&self.doc.active_sheet_id.clone())
                            .first()
                            .copied();
                        self.status_text = format!("已删除计算表「{name}」（Ctrl+Z 可撤销恢复）");
                    }
                    self.recalc_cache();
                }
            }
            AppMsg::BeginTreeRename => {
                self.doc.ensure_sheets();
                self.tree_rename = if let Some(fid) = &self.selected_folder_id {
                    Some((true, fid.clone(), self.doc.folder_name(fid).to_string()))
                } else {
                    let id = self.doc.active_sheet_id.clone();
                    Some((false, id.clone(), self.doc.sheet_name(&id).to_string()))
                };
                self.status_text = "原地重命名：改名后 Enter 确认，Esc 取消".into();
            }
            AppMsg::EditTreeRenameDraft(t) => {
                if let Some((_, _, draft)) = &mut self.tree_rename {
                    *draft = t;
                }
            }
            AppMsg::CommitTreeRename => {
                if self.tree_rename.is_some() {
                    self.commit_tree_rename_if_any();
                    self.recalc_cache();
                }
            }
            AppMsg::CancelTreeRename => {
                self.tree_rename = None;
                self.status_text = "已取消重命名".into();
            }
            AppMsg::MoveTreeNodeInto => {
                // 移入循环：顶层 -> 各文件夹(DFS序) -> 顶层；
                // 文件夹移入时跳过自身与后代（core 防环兜底）
                self.commit_tree_rename_if_any();
                self.doc.ensure_sheets();
                let mut targets = vec![String::new()];
                let mut stack: Vec<String> = self
                    .doc
                    .child_folders("")
                    .iter()
                    .map(|f| f.id.clone())
                    .collect();
                stack.reverse();
                while let Some(fid) = stack.pop() {
                    targets.push(fid.clone());
                    let mut kids: Vec<String> = self
                        .doc
                        .child_folders(&fid)
                        .iter()
                        .map(|f| f.id.clone())
                        .collect();
                    kids.reverse();
                    stack.extend(kids);
                }
                if let Some(fid) = self.selected_folder_id.clone() {
                    let banned: Vec<String> = std::iter::once(fid.clone())
                        .chain(self.doc.folder_descendant_ids(&fid))
                        .collect();
                    targets.retain(|t| !banned.contains(t));
                    let cur = self
                        .doc
                        .folders
                        .iter()
                        .find(|f| f.id == fid)
                        .map(|f| f.parent_id.clone())
                        .unwrap_or_default();
                    let pos = targets.iter().position(|t| *t == cur).unwrap_or(0);
                    let next = targets[(pos + 1) % targets.len()].clone();
                    self.push_undo();
                    if self.doc.move_folder_to_parent(&fid, &next) {
                        self.status_text = if next.is_empty() {
                            format!(
                                "文件夹「{}」已移到顶层（再点「移入」继续循环）",
                                self.doc.folder_name(&fid)
                            )
                        } else {
                            format!(
                                "文件夹「{}」已移入「{}」（再点「移入」继续循环）",
                                self.doc.folder_name(&fid),
                                self.doc.folder_name(&next)
                            )
                        };
                    } else {
                        self.status_text = "移入被拒绝（不能移入自身子级）".into();
                    }
                } else {
                    let cur = self
                        .doc
                        .sheets
                        .iter()
                        .find(|sh| sh.id == self.doc.active_sheet_id)
                        .map(|sh| sh.folder_id.clone())
                        .unwrap_or_default();
                    let pos = targets.iter().position(|t| *t == cur).unwrap_or(0);
                    let next = targets[(pos + 1) % targets.len()].clone();
                    self.push_undo();
                    if self
                        .doc
                        .move_sheet_to_folder(&self.doc.active_sheet_id.clone(), &next)
                    {
                        self.status_text = if next.is_empty() {
                            "当前表已移到顶层（再点「移入」继续循环）".into()
                        } else {
                            format!(
                                "当前表已移入文件夹「{}」（再点「移入」继续循环）",
                                self.doc.folder_name(&next)
                            )
                        };
                    }
                }
                self.recalc_cache();
            }
            AppMsg::DeleteCalcFolder => {
                self.commit_tree_rename_if_any();
                // 选中文件夹优先删它，否则删当前表所在文件夹；
                // 子表/子文件夹上移一层不丢（core delete_folder）
                let target = match &self.selected_folder_id {
                    Some(fid) => fid.clone(),
                    None => self
                        .doc
                        .sheets
                        .iter()
                        .find(|sh| sh.id == self.doc.active_sheet_id)
                        .map(|sh| sh.folder_id.clone())
                        .unwrap_or_default(),
                };
                if target.is_empty() {
                    self.status_text = "未选中文件夹（当前表也不在文件夹中）".into();
                } else {
                    self.push_undo();
                    let name = self.doc.folder_name(&target).to_string();
                    if self.doc.delete_folder(&target) {
                        self.selected_folder_id = None;
                        self.status_text = format!(
                            "已删除文件夹「{name}」，子表/子文件夹上移一层不丢（Ctrl+Z 可撤销）"
                        );
                    }
                    self.recalc_cache();
                }
            }

            AppMsg::LocateSelectedSource => {
                if let Some(idx) = self.selected_row_idx {
                    if !self.locate_row_source_in_drawing(idx) {
                        self.status_text =
                            "当前行无图纸来源（仅公式/手动行），无法在图纸中定位".into();
                    }
                }
            }
            AppMsg::DismissCheckPanel => {
                self.check_panel_hidden = true;
            }
            AppMsg::SelectConst(idx) => {
                self.selected_const_idx = idx;
                if let Some(i) = idx {
                    if let Some(param) = self.doc.parameters.get(i) {
                        self.status_text = format!(
                            "已选常量「{}」={}{}（公式中引用其名称联动，底部「删除常量」可删）",
                            param.name, param.value, param.unit
                        );
                    }
                }
            }
            AppMsg::NewConst => {
                // 新建用户常量 = 新增自定义工程参数并展开参数区改名/改值
                self.add_project_param(None);
                self.selected_const_idx = self.doc.parameters.len().checked_sub(1);
            }
            AppMsg::DeleteConst => match self.selected_const_idx {
                Some(i) if i < self.doc.parameters.len() => {
                    self.delete_project_param(i);
                    self.selected_const_idx = None;
                }
                _ => {
                    self.status_text =
                        "先在左栏底部常量区点选一个用户常量再删除（内置 Φ 常量不可删）".into()
                }
            },
            AppMsg::ExportConsts => {
                let csv = gcsp_core::constants_csv(&builtin_constants(), &self.doc.parameters);
                let proj = self.doc.project_name.clone();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导出常量表")
                        .add_filter("CSV 表格", &["csv"])
                        .set_file_name(format!("{proj}-常量表.csv"))
                        .save_file();
                    match picked {
                        Some(path) => {
                            // UTF-8 BOM：Excel 打开中文不乱码
                            let mut bytes = vec![0xEF, 0xBB, 0xBF];
                            bytes.extend_from_slice(csv.as_bytes());
                            match std::fs::write(&path, bytes) {
                                Ok(_) => AppMsg::XlsxExported(Ok(path)),
                                Err(e) => AppMsg::XlsxExported(Err(format!("导出常量失败: {e}"))),
                            }
                        }
                        None => AppMsg::XlsxExported(Err("已取消导出".into())),
                    }
                });
            }
            AppMsg::ToggleParamsPanel => {
                self.show_params = !self.show_params;
                if self.show_params {
                    // 旧工程参数表为空时先填默认参数（层高/墙厚/保温系数…）方便改
                    if self.doc.parameters.is_empty() {
                        self.push_undo();
                    }
                    if self.doc.ensure_default_parameters() {
                        self.is_dirty = true;
                        self.recalc_cache();
                        self.status_text =
                            "已填入默认工程参数（层高/墙厚/保温系数等），请按实际修改".into();
                    }
                    self.refresh_param_drafts();
                }
            }
            AppMsg::AddProjectParam(preset) => {
                self.add_project_param(if preset == usize::MAX {
                    None
                } else {
                    Some(preset)
                });
            }
            AppMsg::EditProjectParam(idx, field, text) => {
                // 字段: 0=参数名 1=值(草稿+可解析才回写) 2=单位 3=说明 4=分组
                if field == 1 {
                    if idx >= self.param_value_drafts.len() {
                        self.refresh_param_drafts();
                    }
                    if let Some(draft) = self.param_value_drafts.get_mut(idx) {
                        *draft = text.clone();
                    }
                    if let Ok(v) = text.trim().parse::<f64>() {
                        if v.is_finite() {
                            let pname = self
                                .doc
                                .parameters
                                .get(idx)
                                .map(|p| p.name.clone())
                                .unwrap_or_default();
                            if ["层高", "墙厚", "梁高"].contains(&pname.trim()) {
                                self.mark_cad_stale_from(2);
                            }
                            if let Some(param) = self.doc.parameters.get_mut(idx) {
                                param.value = v;
                                // beta.29 手改「层高」即确认整图层高
                                if param.name.trim() == "层高" && v > 0.0 {
                                    self.whole_storey_confirmed_m = Some(v);
                                }
                                self.is_dirty = true;
                                self.recalc_cache();
                            }
                        }
                    }
                } else if let Some(param) = self.doc.parameters.get_mut(idx) {
                    match field {
                        0 => param.name = text,
                        2 => param.unit = text,
                        4 => param.group = text,
                        _ => param.note = text,
                    }
                    self.is_dirty = true;
                    self.recalc_cache();
                }
            }
            AppMsg::DeleteProjectParam(idx) => {
                self.delete_project_param(idx);
            }
            AppMsg::TablePageDelta(delta) => {
                // 纯布局/视图消息：只改页码，不 recalc
                self.table_page = (self.table_page as i64 + delta as i64).max(0) as usize;
            }
            AppMsg::DetectSheetScopes => {
                self.mark_cad_stale_from(0);
                match &self.cad_doc {
                    None => self.status_text = "请先导入图纸，再自动分幅".into(),
                    Some(cad) => {
                        let scopes = detect_sheet_frames(cad);
                        if scopes.is_empty() {
                            // 整图一幅也整图提取层高表预填/提示冲突候选
                            let storey_note = self.prefill_storey_heights(None, true);
                            self.status_text = format!(
                                "自动分幅：未检出图框且图元为一簇（整图一幅）；多层平面并排时可用「分幅框选」工具手动框选{}",
                                if storey_note.is_empty() {
                                    String::new()
                                } else {
                                    format!("；{storey_note}")
                                }
                            );
                        } else {
                            let desc: Vec<String> = scopes
                                .iter()
                                .map(|sc| format!("{}({})", sc.name, sc.source.label()))
                                .collect();
                            self.sheet_scopes = scopes;
                            // 新分幅清单：旧预填记录作废，auto_select 内
                            // 整图提取层高表按分幅楼层重新预填
                            self.storey_prefilled_heights.clear();
                            self.active_scope = None;
                            self.auto_select_plan_scope();
                            // 输入框跟随选定分幅的楼层/预填层高，不再清空
                            match self.active_scope.and_then(|i| self.sheet_scopes.get(i)) {
                                Some(sc) => {
                                    self.scope_floor_input = sc.floor.clone();
                                    self.scope_height_input = sc
                                        .storey_height_m
                                        .map(|v| format!("{v}"))
                                        .unwrap_or_default();
                                    self.scope_floor_count_input =
                                        sc.floor_count.map(|v| format!("{v}")).unwrap_or_default();
                                }
                                None => {
                                    self.scope_floor_input.clear();
                                    self.scope_height_input.clear();
                                    self.scope_floor_count_input.clear();
                                }
                            }
                            // 分幅随图纸存入工程，保存 .gcsp 后重开不需重新分幅
                            self.sync_sheet_scopes_into_doc();
                            self.is_dirty = true;
                            self.geo_candidates.clear();
                            self.geo_scanned_for = None;
                            self.status_text = format!(
                                "自动分幅检出 {} 幅：{}；已选定平面图幅，识别/算量只算该幅，逐幅核对楼层/层高/层数后单幅算量或点「计算全部平面图幅」；分幅随图纸存入工程，保存后重开保留{}",
                                self.sheet_scopes.len(),
                                desc.join("、"),
                                if self.storey_prefill_note.is_empty() {
                                    String::new()
                                } else {
                                    format!("；{}", self.storey_prefill_note)
                                }
                            );
                            self.rerender_cad_preview();
                        }
                    }
                }
            }
            AppMsg::SelectSheetScope(idx) => {
                self.active_scope = idx.filter(|&i| i < self.sheet_scopes.len());
                // beta.27 选幅时按该幅楼层整图层高表预填层高
                // （冲突候选只提示不预填，见常显提示行）
                let storey_note = match self.active_scope {
                    Some(i) => self.prefill_storey_heights(Some(i), false),
                    None => String::new(),
                };
                if let Some(sc) = self.active_scope.and_then(|i| self.sheet_scopes.get(i)) {
                    self.scope_floor_input = sc.floor.clone();
                    self.scope_height_input = sc
                        .storey_height_m
                        .map(|v| format!("{v}"))
                        .unwrap_or_default();
                    self.scope_floor_count_input =
                        sc.floor_count.map(|v| format!("{v}")).unwrap_or_default();
                    self.status_text = format!(
                        "已选定{}「{}」：识别/算量只算此范围（楼层{}，层高{}，层数{}）{}",
                        sc.source.label(),
                        sc.name,
                        if sc.floor.is_empty() {
                            "未指定"
                        } else {
                            &sc.floor
                        },
                        sc.storey_height_m
                            .map(|v| format!("{v}m"))
                            .unwrap_or_else(|| "未填（算量前请填，不自动用默认层高）".into()),
                        sc.floor_count
                            .filter(|c| *c > 0)
                            .map(|c| format!("{c}层"))
                            .unwrap_or_else(|| "1层".into()),
                        if storey_note.is_empty() {
                            String::new()
                        } else {
                            format!("；{storey_note}")
                        }
                    );
                } else {
                    self.scope_floor_input.clear();
                    self.scope_height_input.clear();
                    self.scope_floor_count_input.clear();
                    self.status_text =
                        "已取消分幅：识别/算量按整图进行（整图层高须先确认，见分幅栏确认按钮）"
                            .into();
                }
                // 选定分幅（含选整图）随图纸保存，重开恢复到同一幅；
                // 无分幅时点「整图」不算修改，不标脏
                if !self.sheet_scopes.is_empty() {
                    self.sync_sheet_scopes_into_doc();
                    self.is_dirty = true;
                }
                self.geo_candidates.clear();
                self.geo_scanned_for = None;
                // 第3批：切换图幅画布复位（缩放1/平移清零/
                // 清聚焦重画），不沿用旧视图出现空白画布
                self.reset_cad_view_scope_switch();
            }
            AppMsg::DeleteActiveScope => {
                match self.active_scope.filter(|&i| i < self.sheet_scopes.len()) {
                    Some(i) if self.sheet_scopes[i].source == SheetScopeSource::Manual => {
                        let removed = self.sheet_scopes.remove(i);
                        self.active_scope = None;
                        self.scope_floor_input.clear();
                        self.scope_height_input.clear();
                        self.scope_floor_count_input.clear();
                        self.sync_sheet_scopes_into_doc();
                        self.is_dirty = true;
                        self.geo_candidates.clear();
                        self.geo_scanned_for = None;
                        self.cad_tool = CadTool::Pick;
                        self.reset_cad_view_scope_switch();
                        self.status_text = format!(
                            "已删除框选图幅「{}」，回到整图（已生成计算行未删，如需重算请按整图重新自动算量）",
                            removed.name
                        );
                    }
                    Some(i) => {
                        self.status_text = format!(
                            "图幅「{}」为{}，不是框选图幅，不能用「删除当前框选图幅」删除；点「自动分幅」可重新分幅",
                            self.sheet_scopes[i].name,
                            self.sheet_scopes[i].source.label()
                        );
                    }
                    None => {
                        self.status_text =
                            "当前未选定框选图幅（整图状态），无可删除的框选图幅".into();
                    }
                }
            }
            AppMsg::EditScopeField(field, val) => {
                self.mark_cad_stale_from(2);
                match field {
                    0 => self.scope_floor_input = val.clone(),
                    2 => self.scope_floor_count_input = val.clone(),
                    _ => self.scope_height_input = val.clone(),
                }
                if let Some(i) = self.active_scope.filter(|&i| i < self.sheet_scopes.len()) {
                    if field == 0 {
                        // beta.29 改楼层前记旧推断层数：层数仍为旧
                        // 推断值时随新楼层重推，手改层数不覆盖
                        let prev_inferred = floor_mention_in_text(&self.sheet_scopes[i].floor)
                            .map(|f| f.floor_count());
                        self.sheet_scopes[i].floor = val.trim().to_string();
                        if self.sheet_scopes[i].floor_count.is_none_or(|c| c == 0)
                            || self.sheet_scopes[i].floor_count == prev_inferred
                        {
                            self.sheet_scopes[i].floor_count =
                                floor_mention_in_text(&self.sheet_scopes[i].floor)
                                    .map(|f| f.floor_count());
                        }
                        // beta.27 改楼层即按新楼层整图层高表预填：
                        // 层高仍为自动预填值时先清掉再重算（逐字
                        // 输入 16F 不会卡在 1F 的预填值），手填层高
                        // 不覆盖；冲突候选进常显提示行
                        let recorded = self.storey_prefilled_heights.get(&i).copied();
                        if recorded.is_some_and(|r| {
                            self.sheet_scopes[i]
                                .storey_height_m
                                .is_some_and(|h| (h - r).abs() < 0.001)
                        }) {
                            self.sheet_scopes[i].storey_height_m = None;
                            self.storey_prefilled_heights.remove(&i);
                        }
                        self.prefill_storey_heights(Some(i), false);
                        self.scope_height_input = self.sheet_scopes[i]
                            .storey_height_m
                            .map(|v| format!("{v}"))
                            .unwrap_or_default();
                        self.scope_floor_count_input = self.sheet_scopes[i]
                            .floor_count
                            .map(|v| format!("{v}"))
                            .unwrap_or_default();
                    } else if field == 2 {
                        // beta.29 层数手改（标准层层数，1-200）；
                        // 清空回退按楼层区间推断（生成时兜底）
                        self.sheet_scopes[i].floor_count = val
                            .trim()
                            .parse::<u32>()
                            .ok()
                            .filter(|c| (1..=200).contains(c));
                    } else {
                        self.sheet_scopes[i].storey_height_m = val
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .filter(|v| v.is_finite() && *v > 0.0);
                        // 手改层高后不再是自动预填，改楼层不覆盖
                        self.storey_prefilled_heights.remove(&i);
                    }
                    // 楼层/层高/层数随分幅存入工程，保存后重开保留
                    self.sync_sheet_scopes_into_doc();
                    self.is_dirty = true;
                }
            }
            AppMsg::GenerateAllPlanScopes => {
                // beta.33 生成前预览确认，确认后才写入
                self.auto_preview = Some((self.auto_preview_text(true), true));
            }
            AppMsg::ConfirmAutoPreview(all) => {
                self.auto_preview = None;
                if all {
                    self.generate_all_plan_scopes();
                    self.rerender_cad_preview();
                } else {
                    self.generate_component_rows();
                }
            }
            AppMsg::CancelAutoPreview => {
                self.auto_preview = None;
                self.status_text = "已取消生成，计算书未改动".into();
            }
            AppMsg::EditDwHeight(key, text) => {
                if let Ok(v) = text.trim().parse::<f64>() {
                    if v > 0.0 && v < 10.0 {
                        self.dw_height_overrides.insert(key.clone(), v);
                    }
                }
                self.dw_height_inputs.insert(key, text);
            }
            AppMsg::EditTieField(key, text) => {
                if let Ok(v) = text.trim().parse::<f64>() {
                    if v >= 0.0 && v < 10000.0 {
                        self.tie_overrides.insert(key.clone(), v);
                    }
                }
                self.tie_inputs.insert(key, text);
            }
            AppMsg::ClearIgnoreZones => {
                self.ignore_zones.clear();
                self.sync_sheet_scopes_into_doc();
                self.is_dirty = true;
                self.geo_candidates.clear();
                self.geo_scanned_for = None;
                self.status_text = "已清除全部框选忽略区，请重新几何识别".into();
            }
            AppMsg::TogglePendingGroupIgnored(key) => {
                if !self.pending_ignored_groups.remove(&key) {
                    self.pending_ignored_groups.insert(key);
                }
            }
            AppMsg::ToggleTableColumn(which) => {
                match which {
                    0 => self.settings.show_ref_col = !self.settings.show_ref_col,
                    1 => self.settings.show_source_col = !self.settings.show_source_col,
                    3 => {
                        self.settings.show_location_col = !self.settings.show_location_col;
                        if !self.settings.show_location_col
                            && self.cell_sel.map(|(_, pos)| pos) == Some(1)
                        {
                            self.cell_sel = None;
                            self.cell_seed2 = None;
                            self.fill_drag = None;
                        }
                    }
                    _ => {
                        self.settings.show_note_col = !self.settings.show_note_col;
                        if !self.settings.show_note_col
                            && self.cell_sel.map(|(_, pos)| pos) == Some(10)
                        {
                            self.cell_sel = None;
                            self.cell_seed2 = None;
                            self.fill_drag = None;
                        }
                    }
                }
                tray::save_settings(&self.settings);
            }
            AppMsg::ConfirmWholeStoreyHeight => {
                self.mark_cad_stale_from(2);
                self.confirm_whole_storey_height();
            }
            AppMsg::ToggleReviewColoring => {
                self.review_coloring = !self.review_coloring;
                self.status_text = if self.review_coloring {
                    "复核着色开：构件按类别着色，未被认领的墙层线条标红（先几何识别）".into()
                } else {
                    "复核着色关：按图元原始颜色绘制".into()
                };
                self.rerender_cad_preview();
            }
            AppMsg::ToggleMarkerBadges => {
                self.show_all_marker_badges = !self.show_all_marker_badges;
                self.cad_hover_marker = None;
                self.status_text = if self.show_all_marker_badges {
                    "编号徽章开：几何/平法标记全部显示编号，闭合环徽章按数量聚合（>100 只选中/悬停）"
                        .into()
                } else {
                    "编号徽章关：只显示选中/悬停编号，其余为抽稀小点（放大后小点变多，定位仍大徽章）"
                        .into()
                };
                self.rerender_cad_preview();
            }
            AppMsg::SetCadSideTab(t) => {
                self.show_settings = false;
                self.show_mapping = false;
                self.show_wizard_drawer = false;
                self.cad_side_tab = t;
            }
            AppMsg::ToggleDiagBanner => {
                self.diag_expanded = !self.diag_expanded;
            }
            AppMsg::ToggleFxExpand => {
                self.fx_expanded = !self.fx_expanded;
            }
            AppMsg::TogglePlasterBeamSide => {
                self.plaster_include_beam_side = !self.plaster_include_beam_side;
                self.status_text = if self.plaster_include_beam_side {
                    "抹灰口径：含梁侧/按毛层高（下次自动算量生效，公式[注释]与备注明示）".into()
                } else {
                    "抹灰口径：按净高（层高-梁高，与砌体一致，下次自动算量生效）".into()
                };
            }
            AppMsg::EditCadSearch(t) => {
                self.cad_search = t;
            }
            AppMsg::ToggleUnmappedBlocks => {
                self.show_unmapped_blocks = !self.show_unmapped_blocks;
            }
            AppMsg::ToggleDiagUnsupported => {
                self.diag_unsupported_open = !self.diag_unsupported_open;
            }
            AppMsg::ToggleTemplateHelp => {
                self.template_help_open = !self.template_help_open;
            }
            AppMsg::EditSegManualW(t) => self.seg_manual_w_input = t,
            AppMsg::EditSegManualH(t) => self.seg_manual_h_input = t,
            AppMsg::EditSegManualM3(t) => self.seg_manual_m3_input = t,
            AppMsg::EditSegManualNote(t) => self.seg_manual_note_input = t,
            AppMsg::SetSegManualType(t) => self.seg_manual_type = t.min(2),
            AppMsg::EditSegManualSource(t) => self.seg_manual_source_input = t,
            AppMsg::EditSegHeight(t) => self.seg_height_input = t,
            AppMsg::ApplySegManualArea => {
                let w = self.seg_manual_w_input.trim().parse::<f64>();
                let h = self.seg_manual_h_input.trim().parse::<f64>();
                match (w, h, self.selected_seg_row()) {
                    (Ok(w), Ok(h), Some((_, seg)))
                        if w > 0.0 && h > 0.0 && seg.effective_thickness_m() > 0.0 =>
                    {
                        // 人工扣减体积按实际计量墙厚（改厚后用新厚）
                        let t = seg.effective_thickness_m();
                        let m3 = w * h * t;
                        let note = if self.seg_manual_note_input.trim().is_empty() {
                            format!("宽{w}m×高{h}m×墙厚{t:.3}m")
                        } else {
                            format!(
                                "{}（宽{w}m×高{h}m×墙厚{t:.3}m）",
                                self.seg_manual_note_input.trim()
                            )
                        };
                        self.apply_seg_manual(m3, note);
                    }
                    _ => {
                        self.status_text =
                            "人工扣减（宽×高）：请选中逐笔段并填宽/高（m，正数）".into()
                    }
                }
            }
            AppMsg::ApplySegManualM3 => match self.seg_manual_m3_input.trim().parse::<f64>() {
                Ok(m3) if m3 >= 0.0 => {
                    let note = self.seg_manual_note_input.trim().to_string();
                    self.apply_seg_manual(m3, note);
                }
                _ => self.status_text = "人工扣减（m³）：请填不小于 0 的体积数值".into(),
            },
            AppMsg::ClearSegManual => self.apply_seg_manual(0.0, String::new()),
            AppMsg::ApplySegHeight => match self.seg_height_input.trim().parse::<f64>() {
                Ok(h) if h > 0.0 => self.apply_seg_height(Some(h)),
                _ => self.status_text = "逐段高度：请填正数高度（m）".into(),
            },
            AppMsg::ClearSegHeight => self.apply_seg_height(None),
            AppMsg::EditSegThickness(t) => self.seg_thickness_input = t,
            AppMsg::ApplySegThickness => match self.seg_thickness_input.trim().parse::<f64>() {
                Ok(mm) if mm > 0.0 => self.apply_seg_thickness(Some(mm / 1000.0)),
                _ => self.status_text = "改墙厚：请填墙厚（mm，如240）".into(),
            },
            AppMsg::ClearSegThickness => self.apply_seg_thickness(None),
            AppMsg::EditPickWallHeight(t) => self.pick_wall_height_input = t,
            AppMsg::EditPickWallThickness(t) => self.pick_wall_thickness_input = t,
            AppMsg::PickWallUseStoreyHeight => match self.pick_storey_height() {
                Some((h, src)) => {
                    self.pick_wall_height_input = format!("{h}");
                    self.status_text = format!("拾取墙段墙高已带入{src} {h}m，请核对后确认");
                }
                None => {
                    self.status_text =
                        "拾取墙段：当前图幅层高未填，无法带入；请先在分幅栏填层高或在墙段卡手填墙高"
                            .into()
                }
            },
            AppMsg::PickWallUseDrawingThickness => match &self.picked_wall {
                Some(p) => {
                    let mm = (p.record.thickness_m * 1000.0).round() as i64;
                    self.pick_wall_thickness_input = format!("{mm}");
                    self.status_text = format!("拾取墙段墙厚已带入图示厚 {mm}mm，请核对后确认");
                }
                None => self.status_text = "拾取墙段：先点一笔墙再带入图示厚".into(),
            },
            AppMsg::ConfirmPickedWall => self.confirm_picked_wall(),
            AppMsg::ClearPickedWall => {
                self.picked_wall = None;
                self.cad_highlight_segment = None;
                self.rerender_cad_preview();
                self.status_text = "已清除拾取墙段".into();
            }
            AppMsg::ToggleSegConfirmed => self.toggle_seg_confirmed(),
            AppMsg::ToggleSegEditExpanded => self.seg_edit_expanded = !self.seg_edit_expanded,
            AppMsg::ToggleSegCredExpanded => self.seg_cred_expanded = !self.seg_cred_expanded,
            AppMsg::SplitSegMidpoint => self.split_selected_segment(),
            AppMsg::OpenDraftDir => {
                let dir = std::env::temp_dir().join("squirrel_qty");
                let _ = std::fs::create_dir_all(&dir);
                #[cfg(windows)]
                {
                    let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                }
                self.status_text = format!("草稿目录：{}", dir.display());
            }
            AppMsg::ToggleCadHelp => {
                self.cad_help_expanded = !self.cad_help_expanded;
            }
            AppMsg::CloseAutoResult => {
                self.auto_result = None;
            }
            AppMsg::ToggleMappingPanel => {
                self.show_mapping = !self.show_mapping;
                if self.show_mapping {
                    self.show_settings = false;
                    self.show_wizard_drawer = false;
                }
            }
            AppMsg::ToggleLayerRegions(layer) => {
                let key = (self.active_drawing_id(), layer);
                if !self.expanded_region_layers.remove(&key) {
                    self.expanded_region_layers.insert(key);
                }
            }
            AppMsg::SetCadStep(i) => {
                self.cad_step_override = Some(i.min(4));
            }
            AppMsg::CadPointerExited => {
                if self.cad_drag.is_none()
                    && self.cad_middle_drag.is_none()
                    && (self.cad_hover_region.is_some()
                        || self.cad_hover_marker.is_some()
                        || self.cad_hover.is_some())
                {
                    self.cad_hover = None;
                    self.cad_hover_region = None;
                    self.cad_hover_marker = None;
                    self.rerender_cad_preview();
                }
            }
            AppMsg::ToggleGeoGroup(key) => {
                // beta.33 待核对组默认展开：!key 表示手动收起
                let neg = format!("!{key}");
                if self.geo_expanded_groups.remove(&key) {
                    self.geo_expanded_groups.insert(neg);
                } else if !self.geo_expanded_groups.remove(&neg) {
                    let needs_review = self.geo_candidates.iter().enumerate().any(|(i, c)| {
                        gcsp_cad::geo_group_key_title(c).0 == key
                            && (c.confidence < 0.6
                                || !self.geo_checked.get(i).copied().unwrap_or(false))
                    });
                    self.geo_expanded_groups
                        .insert(if needs_review { neg } else { key });
                }
            }
            AppMsg::MoreGeoGroup(key) => {
                *self.geo_group_visible.entry(key).or_insert(100) += 100;
            }
            AppMsg::SetGeoGroupChecked(key) => {
                self.mark_cad_stale_from(3);
                let idxs: Vec<usize> = self
                    .geo_candidates
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| gcsp_cad::geo_group_key_title(c).0 == key)
                    .map(|(i, _)| i)
                    .collect();
                let all = !idxs.is_empty()
                    && idxs
                        .iter()
                        .all(|&i| self.geo_checked.get(i).copied().unwrap_or(false));
                let low = idxs
                    .iter()
                    .filter(|&&i| self.geo_candidates[i].confidence < 0.6)
                    .count();
                for &i in &idxs {
                    if i < self.geo_checked.len() {
                        self.geo_checked[i] = !all;
                    }
                }
                self.status_text = format!(
                    "整组{} {} 条（含低置信 {low} 条，整组勾选不记反馈学习）",
                    if all { "取消" } else { "勾选" },
                    idxs.len()
                );
            }
            AppMsg::ToggleRebarGroup(key) => {
                let neg = format!("!{key}");
                if self.rebar_expanded_groups.remove(&key) {
                    self.rebar_expanded_groups.insert(neg);
                } else if !self.rebar_expanded_groups.remove(&neg) {
                    let needs_review = self.rebar_annotations.iter().enumerate().any(|(i, a)| {
                        gcsp_cad::rebar_group_key_title(a).0 == key
                            && !self.rebar_checked.get(i).copied().unwrap_or(false)
                    });
                    self.rebar_expanded_groups
                        .insert(if needs_review { neg } else { key });
                }
            }
            AppMsg::MoreRebarGroup(key) => {
                *self.rebar_group_visible.entry(key).or_insert(100) += 100;
            }
            AppMsg::SetRebarGroupChecked(key) => {
                let idxs: Vec<usize> = self
                    .rebar_annotations
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| gcsp_cad::rebar_group_key_title(a).0 == key)
                    .map(|(i, _)| i)
                    .collect();
                let all = !idxs.is_empty()
                    && idxs
                        .iter()
                        .all(|&i| self.rebar_checked.get(i).copied().unwrap_or(false));
                for &i in &idxs {
                    if i < self.rebar_checked.len() {
                        self.rebar_checked[i] = !all;
                    }
                }
                self.status_text = format!(
                    "整组{} {} 条平法标注",
                    if all { "取消" } else { "勾选" },
                    idxs.len()
                );
            }
            AppMsg::SummaryPageDelta(delta) => {
                let total = self.cached_summary_entries.len();
                let page_count = total.div_ceil(SUMMARY_PAGE_SIZE).max(1);
                let cur = self.summary_page.min(page_count - 1) as i64;
                self.summary_page = (cur + delta as i64).clamp(0, page_count as i64 - 1) as usize;
            }
            AppMsg::LocateSummaryRow(idx) => {
                if idx < self.doc.rows.len() {
                    let name = self.doc.rows[idx].name.clone();
                    self.locate_row_in_table(idx);
                    self.status_text = format!("已从汇总定位到计算书第 {} 行「{name}」", idx + 1);
                }
            }
            AppMsg::LocateSummaryDrawing(idx) => {
                if idx < self.doc.rows.len() && !self.locate_row_source_in_drawing(idx) {
                    self.locate_row_in_table(idx);
                    self.status_text =
                        "该汇总项无图纸来源，已定位到计算书行（仅公式/手动行）".into();
                }
            }

            AppMsg::EditName(s) => {
                self.begin_cell_edit(0);
                self.draft.name = s;
                self.sync_draft_and_recalc(false);
            }
            AppMsg::EditLocation(s) => {
                self.begin_cell_edit(9);
                self.draft.location = s;
                self.sync_draft_and_recalc(false);
            }
            AppMsg::ToggleRowExclude(idx) => {
                // beta.7 不计标志：走撤销栈一步，字段随工程保存
                // （core serde default，旧文件默认计入）
                match self.doc.rows.get(idx) {
                    None => {}
                    Some(row) if row.kind != RowKind::Item => {
                        self.status_text = "分部行无不计标志（只对明细行）".into();
                    }
                    Some(row) if row.locked => {
                        self.status_text = format!("行「{}」已锁定，先解锁再改不计标志", row.name);
                    }
                    Some(_) => {
                        self.push_undo();
                        let row = &mut self.doc.rows[idx];
                        row.exclude_from_total = !row.exclude_from_total;
                        let (name, excluded) = (row.name.clone(), row.exclude_from_total);
                        self.is_dirty = true;
                        self.recalc_cache();
                        self.status_text = if excluded {
                            format!("行「{name}」已标为不计（不进小计/汇总/导出合计，Ctrl+Z 撤销）")
                        } else {
                            format!("行「{name}」已恢复计入合计（Ctrl+Z 撤销）")
                        };
                    }
                }
            }
            AppMsg::SelectCell(idx, pos, shift) => {
                // beta.7 单元格选中：只接受可填充列明细行；Shift
                // +点同列另一格设第二种子（两行种子数字递增）
                let cell_ok = fill_column_of(pos).is_some()
                    && self
                        .doc
                        .rows
                        .get(idx)
                        .map(|r| r.kind == RowKind::Item)
                        .unwrap_or(false);
                let mut seed2_set = false;
                if cell_ok && shift {
                    if let Some((sel_row, sel_pos)) = self.cell_sel {
                        if sel_pos == pos && sel_row != idx {
                            self.cell_seed2 = Some(idx);
                            seed2_set = true;
                            self.status_text = format!(
                                "已设两行种子「{}」（第 {}、{} 行）：拖填充柄向下填充（部位/名称/备注数字递增，公式/件数/单位原样复制），Esc 清除",
                                TABLE_COL_NAMES[pos as usize],
                                sel_row.min(idx) + 1,
                                sel_row.max(idx) + 1
                            );
                        }
                    }
                }
                if cell_ok && !seed2_set {
                    self.cell_sel = Some((idx, pos));
                    self.cell_seed2 = None;
                    self.fill_drag = None;
                    if self.selected_row_idx != Some(idx) {
                        self.selected_row_idx = Some(idx);
                        self.load_row_into_draft(idx);
                        let vis_before = self
                            .cached_evals
                            .iter()
                            .take(idx)
                            .filter(|e| e.visible)
                            .count();
                        self.table_page = vis_before / TABLE_PAGE_SIZE;
                    }
                    let seed_note = "；名称/部位/备注末尾数字默认逐级+1递增（1区→2区…），Shift+点同列另一格可设两行种子按差递增";
                    self.status_text = format!(
                        "已选「{}」格：拖右下角蓝方块向下填充{}；编号/引用/工程量/来源/状态不可填充",
                        TABLE_COL_NAMES[pos as usize], seed_note
                    );
                }
            }
            AppMsg::FillDragStart(window_y) => {
                if self.fill_seed_rows().is_some() {
                    self.fill_drag = Some((window_y, 0));
                    tray::set_fill_drag_active(true);
                }
            }
            AppMsg::FillDragMoved(window_y) => {
                if let Some((start_y, cur)) = self.fill_drag {
                    let count = self.fill_count_for_dy(window_y - start_y);
                    if count != cur {
                        self.fill_drag = Some((start_y, count));
                        if count > 0 {
                            if let Some((pos, seed_rows)) = self.fill_seed_rows() {
                                let targets = self.fill_target_rows(&seed_rows, count);
                                let skipped = targets
                                    .iter()
                                    .filter(|&&i| {
                                        self.doc
                                            .rows
                                            .get(i)
                                            .map(|r| r.kind != RowKind::Item || r.locked)
                                            .unwrap_or(true)
                                    })
                                    .count();
                                self.status_text = format!(
                                    "填充预览：「{}」向下 {} 行{}，松手写入，Esc 取消",
                                    TABLE_COL_NAMES[pos as usize],
                                    count,
                                    if skipped > 0 {
                                        format!("（含跳过分部/锁定 {skipped} 行）")
                                    } else {
                                        String::new()
                                    }
                                );
                            }
                        }
                    }
                }
            }
            AppMsg::FillDragReleased(window_y) => {
                if let Some((start_y, stored)) = self.fill_drag.take() {
                    tray::set_fill_drag_active(false);
                    // 松手坐标补齐合并丢弃的末段位移，不少于预览行数
                    let count = self.fill_count_for_dy(window_y - start_y).max(stored);
                    if count > 0 {
                        self.apply_fill(count);
                    }
                }
            }
            AppMsg::FillDragCancel => {
                tray::set_fill_drag_active(false);
                if self.fill_drag.take().is_some() {
                    self.status_text = "已取消填充（未写入）".into();
                } else if self.cell_sel.is_some() {
                    self.cell_sel = None;
                    self.cell_seed2 = None;
                    self.status_text = "已清除单元格选中".into();
                }
            }
            AppMsg::FillDragAbort => {
                // beta.10 捕获丢失不再中断填充：轮询采样左键松开
                // 时提交预览行；只有 Esc 取消。
            }
            AppMsg::FillDragCoalesced => {} // 事件合并丢弃，无状态变化
            AppMsg::EditVarName(s) => {
                if !self.selected_is_group() {
                    self.begin_cell_edit(3);
                    self.draft.var_name = s;
                    self.sync_draft_and_recalc(false);
                }
            }
            AppMsg::EditFormula(s) => {
                if !self.selected_is_group() {
                    self.begin_cell_edit(1);
                    self.draft.formula = s;
                    self.sync_draft_and_recalc(true);
                }
            }
            AppMsg::EditCount(s) => {
                if !self.selected_is_group() {
                    self.begin_cell_edit(2);
                    self.draft.count_expr = s;
                    self.sync_draft_and_recalc(false);
                }
            }
            AppMsg::EditItemCode(s) => {
                self.begin_cell_edit(5);
                self.draft.item_code = s;
                self.sync_draft_and_recalc(false);
            }
            AppMsg::EditItemFeature(s) => {
                self.begin_cell_edit(6);
                self.draft.item_feature = s;
                self.sync_draft_and_recalc(false);
            }
            AppMsg::EditCustomCode(s) => {
                self.begin_cell_edit(8);
                self.draft.custom_code = s;
                self.sync_draft_and_recalc(false);
            }
            AppMsg::CloseMenus => self.close_menus(),
            AppMsg::EscapePressed => {
                if self.any_menu_open() {
                    self.close_menus();
                } else if self.show_settings {
                    self.update(AppMsg::ToggleSettingsPanel, context);
                } else if self.show_wizard_drawer {
                    self.show_wizard_drawer = false;
                }
            }
            AppMsg::ToggleMoreButtons => {
                self.show_more_buttons = !self.show_more_buttons;
            }
            AppMsg::ToggleDetailRail => {
                self.show_detail_rail = !self.show_detail_rail;
            }
            AppMsg::ToggleTreeMenu => {
                self.show_tree_menu = !self.show_tree_menu;
                if self.show_tree_menu {
                    self.show_new_menu = false;
                    self.show_open_menu = false;
                    self.show_more_buttons = false;
                }
            }
            AppMsg::SetDarkTheme(dark) => {
                if self.settings.is_dark != dark {
                    self.update(AppMsg::ToggleDarkTheme, context);
                }
            }
            AppMsg::TableKeyNav(enter) => {
                self.edit_session = None;
                if enter {
                    // 回车下一行；已是最后一行则自动加明细行
                    let len = self.doc.rows.len();
                    match self.selected_row_idx {
                        Some(i) if i + 1 < len => {
                            self.selected_row_idx = Some(i + 1);
                            // beta.7 单元格选中随回车下移同列
                            if let Some((r, pos)) = self.cell_sel {
                                if r == i {
                                    self.cell_sel = Some((i + 1, pos));
                                    self.cell_seed2 = None;
                                }
                            }
                            self.load_row_into_draft(i + 1);
                            self.locate_row_in_table(i + 1);
                        }
                        _ => {
                            self.update(AppMsg::AddItemRow, context);
                        }
                    }
                    // beta.24 框架无编程聚焦 API：合成 Tab 让系统把焦点
                    // 移到下一可聚焦格，尽量自动落格连续录入
                    crate::tray::send_tab_key();
                } else {
                    // Tab 下一格：字段序循环，状态栏提示当前格
                    const FIELDS: [&str; 8] = [
                        "部位",
                        "项目名称",
                        "计算公式",
                        "件数",
                        "引用",
                        "备注",
                        "项目编码",
                        "项目特征",
                    ];
                    self.edit_field = (self.edit_field + 1) % 8;
                    self.status_text = format!(
                        "Tab → {}（点该格继续录入；回车下一行）",
                        FIELDS[self.edit_field as usize]
                    );
                }
            }
            AppMsg::EditNote(s) => {
                self.begin_cell_edit(4);
                self.draft.note = s;
                self.sync_draft_and_recalc(false);
            }
            AppMsg::SelectUnitDropdown(opt) => {
                if !self.selected_is_group() {
                    if let Some(i) = opt.filter(|&i| i < UNIT_OPTIONS.len()) {
                        self.begin_cell_edit(7);
                        self.draft.unit = UNIT_OPTIONS[i].to_string();
                        self.sync_draft_and_recalc(false);
                    }
                }
            }
            AppMsg::AppendFormulaToken(tok) => {
                if !self.selected_is_group() {
                    self.draft.formula.push_str(tok);
                    self.sync_draft_and_recalc(true);
                }
            }
            AppMsg::ApplyFormulaCompletion(chosen) => {
                if !self.selected_is_group() {
                    // 无光标位置 API：以文本末尾近似光标（与补全候选的
                    // 计算口径一致，见 view 中 fx_bar 补全下拉）
                    let cursor: usize = self.draft.formula.len();
                    let (new_formula, _new_cursor): (String, usize) =
                        apply_completion(&self.draft.formula, cursor, &chosen);
                    self.draft.formula = new_formula;
                    self.sync_draft_and_recalc(true);
                }
            }

            AppMsg::AddItemRow => {
                self.push_undo();
                let (pos, lvl, spec) = self.target_insert_pos_and_level();
                let u = match spec {
                    Specialty::Mep => "m",
                    Specialty::Rebar => "kg",
                    Specialty::Decoration => "m²",
                    Specialty::Civil => "m³",
                };
                self.doc.rows.insert(
                    pos,
                    CalcRow::item(lvl, spec, "", "新算量项目", "", "1", u, ""), // beta.22 默认公式空白，不凭空多量
                );
                self.selected_row_idx = Some(pos);
                self.recalc_cache();
                self.load_row_into_draft(pos);
            }
            AppMsg::AddGroupRow => {
                self.push_undo();
                let (pos, lvl, spec) =
                    if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                        let r = &self.doc.rows[idx];
                        if r.kind == RowKind::Group {
                            (
                                self.branch_range(idx).end,
                                (r.level + 1).min(3),
                                r.specialty,
                            )
                        } else {
                            ((idx + 1).min(self.doc.rows.len()), r.level, r.specialty)
                        }
                    } else {
                        (self.doc.rows.len(), 0, Specialty::Civil)
                    };
                self.doc
                    .rows
                    .insert(pos, CalcRow::group(lvl, spec, "新建分部"));
                self.selected_row_idx = Some(pos);
                self.recalc_cache();
                self.load_row_into_draft(pos);
            }
            AppMsg::PromoteLevel => {
                self.push_undo();
                if let Some(i) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    if self.doc.rows[i].level > 0 {
                        self.doc.rows[i].level -= 1;
                        self.recalc_cache();
                    }
                }
            }
            AppMsg::DemoteLevel => {
                self.push_undo();
                if let Some(i) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    if self.doc.rows[i].level < 3 {
                        self.doc.rows[i].level += 1;
                        self.recalc_cache();
                    }
                }
            }
            AppMsg::DuplicateSelectedRow => {
                if let Some(i) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    self.push_undo();
                    let mut copy = self.doc.rows[i].clone();
                    copy.var_name.clear();
                    copy.locked = false;
                    self.doc.rows.insert(i + 1, copy);
                    self.selected_row_idx = Some(i + 1);
                    // beta.7 复制行成为选中行，单元格选中跟随新行
                    if let Some((r, pos)) = self.cell_sel {
                        if r == i {
                            self.cell_sel = Some((i + 1, pos));
                        }
                    }
                    self.cell_seed2 = None;
                    self.recalc_cache();
                    self.load_row_into_draft(i + 1);
                }
            }
            AppMsg::MoveRowUp => {
                if let Some(i) = self
                    .selected_row_idx
                    .filter(|&i| i > 0 && i < self.doc.rows.len() && !self.doc.rows[i].locked)
                {
                    self.push_undo();
                    self.doc.rows.swap(i, i - 1);
                    self.selected_row_idx = Some(i - 1);
                    if let Some((r, pos)) = self.cell_sel {
                        if r == i {
                            self.cell_sel = Some((i - 1, pos));
                        }
                    }
                    self.cell_seed2 = None;
                    self.recalc_cache();
                    self.load_row_into_draft(i - 1);
                }
            }
            AppMsg::MoveRowDown => {
                if let Some(i) = self
                    .selected_row_idx
                    .filter(|&i| i + 1 < self.doc.rows.len() && !self.doc.rows[i].locked)
                {
                    self.push_undo();
                    self.doc.rows.swap(i, i + 1);
                    self.selected_row_idx = Some(i + 1);
                    if let Some((r, pos)) = self.cell_sel {
                        if r == i {
                            self.cell_sel = Some((i + 1, pos));
                        }
                    }
                    self.cell_seed2 = None;
                    self.recalc_cache();
                    self.load_row_into_draft(i + 1);
                }
            }
            AppMsg::DeleteSelectedRow => {
                if let Some(i) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    if self.doc.rows[i].locked {
                        self.status_text =
                            format!("行「{}」已锁定，先解锁再删除", self.doc.rows[i].name);
                    } else {
                        self.push_undo();
                        let removed_name = self.doc.rows[i].name.clone();
                        self.doc.rows.remove(i);
                        // beta.7 删除后行下标整体前移，单元格选中失效清除
                        self.cell_sel = None;
                        self.cell_seed2 = None;
                        self.fill_drag = None;
                        if self.focus_group_idx == Some(i) {
                            self.focus_group_idx = None;
                            self.focus_only = false;
                        }
                        let len = self.doc.rows.len();
                        self.selected_row_idx = if len == 0 { None } else { Some(i.min(len - 1)) };
                        self.recalc_cache();
                        if let Some(ni) = self.selected_row_idx {
                            self.load_row_into_draft(ni);
                        }
                        self.status_text =
                            format!("已删除「{removed_name}」（可点击顶部「撤销」恢复）");
                    }
                }
            }

            AppMsg::SelectWizardSpec(sp) => {
                self.wizard_spec = sp;
                if let Some(&first) = WizardKind::for_specialty(sp).first() {
                    self.load_wizard_defaults(first);
                }
            }
            AppMsg::SelectWizard(kind) => self.load_wizard_defaults(kind),
            AppMsg::EditWizardField(idx, val) => {
                if idx < 5 {
                    self.wizard_vals[idx] = val;
                    self.refresh_wizard_preview();
                }
            }
            AppMsg::ApplyWizardToTree => {
                if self.target_division().is_none() {
                    self.status_text =
                        "公式模板：未选中目标分部，请先在计算书选中分部行再确认加入".into();
                    return;
                }
                self.push_undo();
                let (mut pos, lvl, _) = self.target_insert_pos_and_level();
                let rows = self.wizard_kind.build_rows(lvl, &self.wizard_vals);
                let cnt = rows.len();
                for r in rows {
                    self.doc.rows.insert(pos, r);
                    pos += 1;
                }
                let last = pos.saturating_sub(1);
                self.selected_row_idx = Some(last);
                self.recalc_cache();
                self.load_row_into_draft(last);
                self.status_text = format!("已插入【{}】共 {cnt} 行", self.wizard_kind.title());
            }

            AppMsg::PickImportCad => {
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导入图纸 (.dwg / .dxf / .pdf / .png / .jpg)")
                        .add_filter("图纸", &["dwg", "dxf", "pdf", "png", "jpg", "jpeg"])
                        .pick_file();
                    match picked {
                        Some(path) => {
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "扫描PDF".into());
                            match load_cad_file_typed(&path) {
                                Err(e) if e.is_scanned_pdf() => {
                                    AppMsg::CadScanPdfDetected(name, e.to_string())
                                }
                                other => AppMsg::CadLoaded(other.map_err(|e| e.to_string())),
                            }
                        }
                        None => AppMsg::CadLoaded(Err("已取消导入图纸".into())),
                    }
                });
            }
            AppMsg::PickImportCadBatch => {
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("批量导入图纸（可多选 .dwg / .dxf / .pdf / .png / .jpg）")
                        .add_filter("图纸", &["dwg", "dxf", "pdf", "png", "jpg", "jpeg"])
                        .pick_files();
                    match picked {
                        Some(paths) if !paths.is_empty() => AppMsg::CadBatchLoaded(
                            paths
                                .iter()
                                .map(|p| {
                                    (
                                        p.file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| "图纸".into()),
                                        load_cad_file(p),
                                    )
                                })
                                .collect(),
                        ),
                        _ => AppMsg::CadBatchLoaded(vec![(
                            String::new(),
                            Err("已取消批量导入".into()),
                        )]),
                    }
                });
            }
            AppMsg::CadBatchLoaded(results) => {
                let total = results.len();
                let mut ok_names: Vec<String> = Vec::new();
                let mut errs: Vec<String> = Vec::new();
                for (fname, r) in results {
                    match r {
                        Ok(cad) => {
                            ok_names.push(cad.display_name.clone());
                            // 逐张走单张导入流程（自动主体缩放/诊断横幅同单张），
                            // 最后一张成为当前图纸；撤销栈每张一条可逐步回退
                            self.update(AppMsg::CadLoaded(Ok(cad)), context);
                        }
                        Err(e) => {
                            // 扫描 PDF 不只报错：挂手动量测入口横幅
                            // （TODO(cad): 改按可区分错误类型判断）
                            if e.contains("扫描") {
                                self.scan_pdf_notice = Some((fname.clone(), e.clone()));
                            }
                            errs.push(if fname.is_empty() {
                                e
                            } else {
                                format!("{fname}：{e}")
                            });
                        }
                    }
                }
                self.status_text = format!(
                    "批量导入完成：共 {total} 个文件，成功 {} 张（{}），失败 {} 个{}。当前显示最后一张成功图纸，可在图纸集列表切换",
                    ok_names.len(),
                    ok_names.join("、"),
                    errs.len(),
                    if errs.is_empty() {
                        String::new()
                    } else {
                        format!("：{}", errs.join("；"))
                    }
                );
                if self.scan_pdf_notice.is_some() {
                    self.tab = WorkspaceTab::Cad;
                    self.status_text.push_str(
                        "。其中扫描 PDF 可走手动量测：见图纸页横幅「创建手动量测图纸」+ 两点校准 + 描面积；或转 PNG/JPG 导入作底图后 OCR 识别文字",
                    );
                }
            }
            AppMsg::LoadDemoCad => {
                self.update(AppMsg::CadLoaded(Ok(build_demo_drawing())), context);
            }
            AppMsg::CadLoaded(Ok(cad)) => {
                // 新图纸分幅为空；旧图纸分幅已在变更时同步回其 doc
                // 槽位（sync_sheet_scopes_into_doc），清空工作副本不丢失
                self.sheet_scopes.clear();
                self.active_scope = None;
                self.scope_floor_input.clear();
                self.scope_height_input.clear();
                self.scope_floor_count_input.clear();
                self.storey_prefill_note.clear();
                self.storey_prefilled_heights.clear();
                self.scope_drag_start = None;
                self.rebar_annotations.clear();
                self.rebar_checked.clear();
                self.rebar_scanned_for = None;
                self.geo_candidates.clear();
                self.geo_checked.clear();
                self.geo_scanned_for = None;
                self.geo_selected = None;
                self.push_undo();
                let d_id = format!("D{:02}", self.doc.drawings.len() + 1);
                let payload_json = cad.to_json().unwrap_or_default();
                let d_name = cad.display_name.clone();
                let sha = cad.source_sha256.clone();
                let unit_txt = format!("{}（来源：{}）", cad.unit_label, cad.unit_source.label());
                let import_warn = cad_import_warning(&cad);
                self.cad_mm_to_m = (cad.scale - 0.001).abs() < 1e-12;
                self.doc.drawings.push(SavedCadDrawing {
                    id: d_id.clone(),
                    name: d_name.clone(),
                    source_sha256: sha,
                    unit_mm_to_m: self.cad_mm_to_m,
                    payload_json,
                    building: String::new(),
                    floor: String::new(),
                    discipline: String::new(),
                    sheet_no: String::new(),
                    revision: String::new(),
                    sheet_scopes: Vec::new(),
                    active_sheet_scope: None,
                    ignore_zones: Vec::new(),
                });
                self.active_drawing_idx = Some(self.doc.drawings.len() - 1);
                self.cad_highlight_layer = None;
                self.cad_focus_bounds = None;
                self.cad_selected_region = None;
                self.cad_hover_region = None;
                self.cad_measure_first = None;
                self.cad_poly_pts.clear();
                self.calib_first = None;
                self.calib_raw_dist = None;
                self.cad_pending = None;
                self.cad_excluded_blocks.clear();
                self.diff_report.clear();
                self.diff_held.clear();
                self.status_text = match &import_warn {
                    Some(w) => format!("已导入 [{d_id}] {d_name}，单位 {unit_txt}。{w}"),
                    None => format!(
                        "已导入 [{d_id}] {d_name}，单位 {unit_txt}（已自动缩放至主体范围；已嵌入工程，保存 .gcsp 不丢失；右侧可填楼层/专业/图号/版本）"
                    ),
                };
                self.cad_doc = Some(cad);
                self.cad_zoom = 1.0;
                self.cad_pan_x = 0.0;
                self.cad_pan_y = 0.0;
                self.cad_invalidate_frame_view();
                self.tab = WorkspaceTab::Cad;
                self.diag_expanded = false;
                self.settings.show_wizard = false;
                self.refresh_cad_caches();
                // beta.24 导入即自动分幅选平面图幅并定位放大填满画布
                self.auto_select_plan_scope();
                self.rerender_cad_preview();
            }
            AppMsg::CadLoaded(Err(e)) => {
                // 兜底：其他入口的扫描 PDF 错误同样走手动量测引导
                // （TODO(cad): 改按可区分错误类型判断，不靠文案）
                if e.contains("扫描") {
                    self.update(AppMsg::CadScanPdfDetected("扫描PDF".into(), e), context);
                } else {
                    self.status_text = e;
                }
            }
            AppMsg::CadScanPdfDetected(name, err) => {
                self.scan_pdf_notice = Some((name.clone(), err));
                self.tab = WorkspaceTab::Cad;
                self.status_text = format!(
                    "「{name}」是扫描 PDF（仅图片、无矢量几何，不能自动取量）。可点横幅「创建手动量测图纸」，对照原 PDF 先两点校准比例，再用测长/描面积量测；或转 PNG/JPG 导入作底图后 OCR 识别文字；或转 DXF/DWG 后重新导入自动取量"
                );
            }
            AppMsg::DismissScanPdfNotice => {
                self.scan_pdf_notice = None;
                self.status_text = "已关闭扫描 PDF 手动量测提示".into();
            }
            AppMsg::CreateManualSheet => {
                let name = self
                    .scan_pdf_notice
                    .take()
                    .map(|(n, _)| n)
                    .unwrap_or_else(|| "扫描PDF".into());
                self.update(AppMsg::CadLoaded(Ok(manual_sheet_document(&name))), context);
                self.calib_active = true;
                self.cad_tool = CadTool::MeasureLength;
                self.status_text = "已创建手动量测图纸（空白网格、无图片底图）。请对照原 PDF：先在画布点已知实际距离的两端做两点校准并填实际米数应用，再用测长/描面积手动量测；未校准前数值不可入表。需 OCR 识别文字请转 PNG/JPG 导入作底图".into();
            }
            AppMsg::ToggleCalib => {
                self.calib_active = !self.calib_active;
                self.calib_first = None;
                if !self.calib_active {
                    self.calib_raw_dist = None;
                }
                self.status_text = if self.calib_active {
                    "两点校准已开启：在画布依次点已知实际距离的两端，再填实际距离（米）点「应用校准」".into()
                } else {
                    "两点校准已取消".into()
                };
            }
            AppMsg::EditCalibMeters(v) => self.calib_meters_input = v,
            AppMsg::EditManualScale(v) => self.manual_scale_input = v,
            AppMsg::ApplyCalib => {
                let meters: Result<f64, _> = self.calib_meters_input.trim().parse();
                match (self.calib_raw_dist, meters) {
                    (Some(raw), Ok(m)) if raw > 0.0 && m.is_finite() && m > 0.0 => {
                        let scale = m / raw;
                        if let Some(cad) = &mut self.cad_doc {
                            match cad.set_manual_scale(scale, "校准") {
                                Ok(()) => {
                                    self.persist_active_cad_into_doc();
                                    self.is_dirty = true;
                                    self.refresh_cad_caches();
                                    self.calib_active = false;
                                    self.calib_first = None;
                                    self.calib_raw_dist = None;
                                    self.status_text = format!(
                                        "两点校准完成：{raw:.2} 图纸单位 = {m} m，比例 scale={scale:.6} 米/单位（来源：手动校准）；后续测长/描面积按此换算，请再量一条已知边复核"
                                    );
                                }
                                Err(e) => self.status_text = e,
                            }
                        } else {
                            self.status_text = "请先导入图纸或创建手动量测图纸，再应用校准".into();
                        }
                    }
                    (None, _) => {
                        self.status_text =
                            "尚未取两点：点「两点校准」后在画布依次点已知距离两端".into()
                    }
                    _ => {
                        self.status_text =
                            "实际距离须为正数（米，如 3.6），请修正后再应用校准".into()
                    }
                }
            }
            AppMsg::ApplyManualScale => {
                let parsed: Result<f64, _> = self.manual_scale_input.trim().parse();
                match parsed {
                    Ok(scale) if scale.is_finite() && scale > 0.0 => {
                        if let Some(cad) = &mut self.cad_doc {
                            match cad.set_manual_scale(scale, "手动比例") {
                                Ok(()) => {
                                    self.persist_active_cad_into_doc();
                                    self.is_dirty = true;
                                    self.refresh_cad_caches();
                                    self.status_text = format!(
                                        "手动比例已应用：scale={scale} 米/图纸单位（来源：手动）；测长/面积按此换算，请量一条已知边复核"
                                    );
                                }
                                Err(e) => self.status_text = e,
                            }
                        } else {
                            self.status_text = "请先导入图纸或创建手动量测图纸，再应用比例".into();
                        }
                    }
                    _ => {
                        self.status_text =
                            "比例须为正数（米/图纸单位，如 mm 图纸填 0.001），请修正后再应用".into()
                    }
                }
            }
            AppMsg::FinishPolygonMeasure => {
                if self.cad_poly_pts.len() < 3 {
                    self.status_text = "描面积至少点 3 个顶点后再完成".into();
                } else {
                    let scale = self.cad_scale_len();
                    let area = polygon_area_m2(&self.cad_poly_pts, scale);
                    let n = self.cad_poly_pts.len();
                    let d_id = self.active_drawing_id();
                    self.cad_pending = Some(PendingMeasure {
                        layer: "手动描量测".into(),
                        block_name: None,
                        kind: MeasureKind::Area,
                        value: area,
                        unit: "m²".into(),
                        label: format!("{d_id} / 手动描面积({n}顶点) / 面积"),
                        name: "手动描面积".into(),
                    });
                    self.cad_poly_pts.clear();
                    self.status_text = format!(
                        "描面积完成：{n} 个顶点，面积 {area:.3}m²（按当前比例换算，未校准图纸须先校准）。右侧「确认入表」写入计算书"
                    );
                }
            }
            AppMsg::UndoPolygonPoint => {
                self.cad_poly_pts.pop();
                self.status_text = format!(
                    "描面积：已撤销上一点，剩 {} 个顶点",
                    self.cad_poly_pts.len()
                );
            }
            AppMsg::ClearPolygonPoints => {
                self.cad_poly_pts.clear();
                self.status_text = "描面积：已清空顶点".into();
            }
            AppMsg::SelectSavedDrawing(idx) => {
                self.rebar_annotations.clear();
                self.rebar_checked.clear();
                self.rebar_scanned_for = None;
                self.geo_candidates.clear();
                self.geo_checked.clear();
                self.geo_scanned_for = None;
                self.geo_selected = None;
                self.cad_highlight_layer = None;
                self.cad_hover_region = None;
                self.cad_poly_pts.clear();
                self.restore_drawing_at(idx);
            }
            AppMsg::SetCadUnit(unit) => {
                if let Some(cad) = &mut self.cad_doc {
                    cad.set_manual_unit(unit);
                }
                self.cad_mm_to_m = unit == DrawingUnit::Millimeter;
                self.persist_active_cad_into_doc();
                self.is_dirty = true;
                self.refresh_cad_caches();
                self.status_text = format!(
                    "图纸单位已手动设为 {}（来源：手动，scale={}），量测数值按新单位换算",
                    unit.label(),
                    unit.scale_to_m()
                );
            }
            AppMsg::ToggleCadLayerVisible(name) => {
                if let Some(ref mut cad) = self.cad_doc {
                    if let Some(l) = cad.layers.get_mut(&name) {
                        l.visible = !l.visible;
                    }
                }
                self.persist_active_cad_into_doc();
                self.is_dirty = true;
                self.rerender_cad_preview();
            }
            AppMsg::ToggleCadLayerSemantic(name) => {
                if let Some(ref mut cad) = self.cad_doc {
                    if let Some(l) = cad.layers.get_mut(&name) {
                        l.semantic = if l.semantic == LayerSemantic::Quantifiable {
                            LayerSemantic::NonQuantifiable
                        } else {
                            LayerSemantic::Quantifiable
                        };
                    }
                }
                self.persist_active_cad_into_doc();
                self.is_dirty = true;
                self.refresh_cad_caches();
            }
            AppMsg::ClearCadHighlight => {
                self.picked_wall = None;
                self.cad_highlight_segment = None;
                self.cad_highlight_layer = None;
                self.cad_selected_region = None;
                self.cad_focus_bounds = None;
                self.cad_zoom = 1.0;
                self.cad_pan_x = 0.0;
                self.cad_pan_y = 0.0;
                self.cad_view_changed();
                self.rerender_cad_preview();
            }
            AppMsg::FocusCadLayer(lname) => {
                self.focus_cad_layer(&lname.clone());
                self.rerender_cad_preview();
                self.status_text = format!("已定位到图层 [{lname}]（琥珀金高亮）");
            }
            AppMsg::FocusCadRegion(lname, ridx) => {
                let no = self
                    .cad_doc
                    .as_ref()
                    .and_then(|c| region_global_number(c, &lname, ridx))
                    .unwrap_or(ridx + 1);
                self.focus_cad_region(&lname.clone(), ridx);
                self.rerender_cad_preview();
                self.status_text = format!("已定位到闭合环 #{no}（图层 [{lname}]，红色徽章）");
            }
            AppMsg::CadShowFullBounds => {
                if let Some(cad) = &self.cad_doc {
                    self.cad_focus_bounds = Some(cad.bounds);
                    self.cad_zoom = 1.0;
                    self.cad_pan_x = 0.0;
                    self.cad_pan_y = 0.0;
                    self.cad_view_changed();
                    self.rerender_cad_preview();
                    self.status_text =
                        "已显示全图（含远处图框/离群图元）；点「适应」按墙柱外包显示".into();
                }
            }
            AppMsg::CadCycleCanvasSize => {
                // beta.36 档位循环：填满(0) → 800 → 960 → 1120 → 填满
                self.cad_canvas_w = match self.cad_canvas_w as i32 {
                    0 => 800.0,
                    800 => 960.0,
                    960 => 1120.0,
                    _ => 0.0,
                };
                self.status_text = format!(
                    "画布{}，实际显示宽度 {}px（点击图纸编号可选中闭合环）",
                    if self.cad_canvas_w > 0.0 {
                        format!("上限 {}px", self.cad_canvas_w as i32)
                    } else {
                        "填满视窗".into()
                    },
                    self.eff_canvas_w() as i32,
                );
            }
            AppMsg::CadCanvasClicked(sx, sy) => {
                self.pick_cad_at(sx, sy);
            }
            AppMsg::CadPointerPressed(sx, sy, middle, ox, oy) => {
                self.cad_hover = Some((sx, sy, Instant::now()));
                self.cad_canvas_origin = Some((ox, oy));
                tray::note_canvas_origin(ox, oy);
                if middle {
                    // 中键：双击适应窗口，单按拖拽平移（左键留给拾取）
                    let now = Instant::now();
                    let double = self
                        .cad_last_middle_press
                        .map(|t| now.duration_since(t) < Duration::from_millis(400))
                        .unwrap_or(false);
                    self.cad_last_middle_press = Some(now);
                    if double {
                        self.cad_middle_drag = None;
                        self.cad_fit_body();
                    } else {
                        self.cad_middle_drag = Some((sx, sy));
                    }
                    return;
                }
                self.cad_drag = Some((sx, sy, sx, sy, false));
                if matches!(self.cad_tool, CadTool::ScopeSelect | CadTool::IgnoreZone) {
                    let cv_w = self.eff_canvas_w();
                    let opts = self.cad_render_options_light();
                    self.scope_drag_start = self.cad_doc.as_ref().map(|cad| {
                        screen_to_world(
                            cad,
                            960,
                            self.cad_logical_h(),
                            &opts,
                            sx / cv_w * 960.0,
                            sy / cv_w * 960.0,
                        )
                    });
                }
            }
            AppMsg::CadPointerMoved(sx, sy, left_pressed, middle_pressed, ox, oy) => {
                self.cad_hover = Some((sx, sy, Instant::now()));
                self.cad_canvas_origin = Some((ox, oy));
                tray::note_canvas_origin(ox, oy);
                // 中键拖拽平移（评审 beta.17）
                if middle_pressed {
                    self.cad_last_middle_move = Some(Instant::now());
                    self.cad_middle_active_until =
                        Some(Instant::now() + Duration::from_millis(CAD_MIDDLE_ACTIVE_MS));
                    if let Some((lx, ly)) = self.cad_middle_drag {
                        self.cad_drag_pan(sx - lx, sy - ly); // 只变换位图，不重绘防闪烁
                    }
                    self.cad_middle_drag = Some((sx, sy));
                    return;
                } else if self.cad_middle_drag.take().is_some() {
                    self.cad_middle_active_until = None;
                    self.rerender_cad_preview(); // 中键松手单次全量渲染
                }
                // 闭合环徽章悬停：拾取/点选面积工具下节流 80ms 计算悬停环，
                // 仅悬停环变化时更新状态并重绘（工具栏同步显示环号）。
                // 拖拽平移中不算悬停，避免与平移抢状态。
                // 交互中（拖拽/中键/滚轮停稳等待）冻结悬停/吸附
                // 文本：tray 中键平移时 WinUI 指针事件的
                // middle_pressed 可能为 false，旧版此处照常更新
                // 悬停环与吸附文本，工具栏/状态文本逐帧跳变闪烁。
                if !left_pressed
                    && !self.cad_interacting()
                    && matches!(self.cad_tool, CadTool::Pick | CadTool::MeasureArea)
                    && !self.calib_active
                {
                    let due = self
                        .cad_last_hover_check
                        .map(|t| t.elapsed() >= Duration::from_millis(120))
                        .unwrap_or(true);
                    if due {
                        self.cad_last_hover_check = Some(Instant::now());
                        let cv_w = self.eff_canvas_w();
                        let px = sx / cv_w * 960.0;
                        let py = sy / cv_w * 960.0;
                        let opts = self.cad_render_options_light();
                        let (hover, hover_marker) = match self.cad_doc.as_ref() {
                            Some(cad) => {
                                let (wx, wy) =
                                    screen_to_world(cad, 960, self.cad_logical_h(), &opts, px, py);
                                let view = opts
                                    .focus_bounds
                                    .unwrap_or_else(|| cad.effective_view_bounds());
                                let _ = view;
                                // beta.30 B4 悬停容差改屏幕像素口径16px，
                                // 移开稍远即无悬停、徽章消失（旧版跨度6%太宽）
                                let (vscale, _) =
                                    view_transform(cad, 960, self.cad_logical_h(), &opts);
                                let tol = 16.0 / vscale.max(1e-9);
                                // 第3批：拾取只选墙段不再悬停闭合环，
                                // 闭合环悬停只留「点选面积」工具
                                let hover = if self.cad_tool == CadTool::MeasureArea {
                                    nearest_closed_region(cad, wx, wy, tol)
                                        .map(|r| (r.layer, r.region_index, r.number))
                                } else {
                                    None
                                };
                                // beta.28 悬停几何/平法标记：编号徽章
                                // 开关关时拾取指针 14 逻辑像素内最近
                                // 标记画琥珀编号徽章；开关开时全部
                                // 徽章已显示，不拾取。容差小、变化稀疏
                                // （进/出标记才变），且已节流 120ms。
                                let hover_marker = if self.show_all_marker_badges {
                                    None
                                } else {
                                    let (scale, _) =
                                        view_transform(cad, 960, self.cad_logical_h(), &opts);
                                    self.nearest_marker(wx, wy, 14.0 / scale.max(1e-9))
                                };
                                (hover, hover_marker)
                            }
                            None => (None, None),
                        };
                        if hover != self.cad_hover_region {
                            let had_hover = self.cad_hover_region.is_some();
                            self.cad_hover_region = hover;
                            // beta.30 B4 移开消失优先：悬停→无或
                            // 进/出环时重绘（120ms节流+双缓冲合并）；
                            // 真机若闪可退为只消失时重绘
                            if had_hover || self.cad_hover_region.is_some() {
                                self.rerender_cad_preview();
                            }
                        }
                        if hover_marker != self.cad_hover_marker {
                            self.cad_hover_marker = hover_marker;
                            // 悬停标记徽章需换帧才可见：仅进/出标记
                            // 时触发（双缓冲翻帧，帧内容只差一个
                            // 徽章）；拖拽/缩放交互中上方已冻结拾取，
                            // 渲染在途时 rerender 自行记 pending 合并。
                            self.rerender_cad_preview();
                        }
                    }
                }
                // 测量工具下悬停吸附提示（节流 150ms，避免逐帧扫描全部图元）
                if self.cad_tool != CadTool::Pick && !left_pressed && !self.cad_interacting() {
                    let due = self
                        .cad_last_snap_check
                        .map(|t| t.elapsed() >= Duration::from_millis(200))
                        .unwrap_or(true);
                    if due {
                        self.cad_last_snap_check = Some(Instant::now());
                        let cv_w = self.eff_canvas_w();
                        let px = sx / cv_w * 960.0;
                        let py = sy / cv_w * 960.0;
                        let opts = self.cad_render_options_light();
                        if let Some(cad) = &self.cad_doc {
                            let (wx, wy) =
                                screen_to_world(cad, 960, self.cad_logical_h(), &opts, px, py);
                            let view = opts
                                .focus_bounds
                                .unwrap_or_else(|| cad.effective_view_bounds());
                            let span = ((view.2 - view.0).max(view.3 - view.1)).max(1.0);
                            let tol = (span * 0.025 / self.cad_zoom.max(0.25)).max(1e-6);
                            let snap_txt = match snap_point(cad, wx, wy, tol) {
                                Some(sp) => format!(
                                    "吸附：{} [{}] ({:.1}, {:.1})",
                                    sp.kind.label(),
                                    sp.layer,
                                    sp.x,
                                    sp.y
                                ),
                                None => "吸附：无（容差内无端点/交点/圆心）".into(),
                            };
                            if snap_txt != self.cad_snap_text {
                                self.cad_snap_text = snap_txt;
                            }
                        }
                    }
                }
                if let Some((x0, y0, lx, ly, moved)) = self.cad_drag {
                    if !left_pressed {
                        // 按钮已松开但没收到 released（移出画布）：结束拖拽并补全量渲染
                        self.cad_drag = None;
                        if moved {
                            self.rerender_cad_preview();
                        }
                    } else {
                        let total = ((sx - x0).powi(2) + (sy - y0).powi(2)).sqrt();
                        let now_moved = moved || total > 5.0; // 5 DIP 阈值区分点击与拖拽
                        if now_moved
                            && matches!(self.cad_tool, CadTool::ScopeSelect | CadTool::IgnoreZone)
                        {
                            // 分幅框选拖拽不平移，松手成框
                            self.cad_drag = Some((x0, y0, sx, sy, true));
                        } else if now_moved {
                            self.cad_drag_pan(sx - lx, sy - ly);
                            self.cad_drag = Some((x0, y0, sx, sy, true)); // 位图偏移预览，松手全量渲染
                        } else {
                            self.cad_drag = Some((x0, y0, sx, sy, false));
                        }
                    }
                }
            }
            AppMsg::CadPointerCoalesced => {} // 事件合并丢弃，无状态变化
            AppMsg::CadFrameOpened(seq) => {
                // 后帧解码完成才翻帧：翻帧前旧帧带仿射继续显示，
                // 不露底色闪空白
                self.promote_cad_frame(seq);
            }
            AppMsg::CadFrameFailed(seq) => {
                let back = 1 - self.cad_frame_front;
                if self.cad_frame_pending_open == Some(seq)
                    && self.cad_frames[back].as_ref().map(|f| f.seq) == Some(seq)
                {
                    self.cad_frames[back] = None;
                    self.cad_frame_pending_open = None;
                    self.status_text = "图纸预览帧解码失败，继续显示上一帧".into();
                }
            }
            AppMsg::CadPointerReleased(sx, sy) => {
                if let Some((lx, ly)) = self.cad_middle_drag.take() {
                    self.cad_drag_pan(sx - lx, sy - ly); // 补齐合并丢弃的位移
                    self.cad_middle_active_until = None;
                    self.rerender_cad_preview();
                    return;
                }
                // 补齐事件合并丢弃的最后一段位移，再松手全量渲染；
                // 预览变换不清，新帧换上时清（防旧图跳回闪烁）
                let was_drag = match self.cad_drag.take() {
                    Some((_, _, lx, ly, true)) => {
                        if !matches!(self.cad_tool, CadTool::ScopeSelect | CadTool::IgnoreZone) {
                            self.cad_drag_pan(sx - lx, sy - ly);
                        }
                        true
                    }
                    _ => false,
                };
                if matches!(self.cad_tool, CadTool::ScopeSelect | CadTool::IgnoreZone) {
                    if let (Some(a), Some(cad)) =
                        (self.scope_drag_start.take(), self.cad_doc.clone())
                    {
                        let cv_w = self.eff_canvas_w();
                        let opts = self.cad_render_options_light();
                        let b = screen_to_world(
                            &cad,
                            960,
                            self.cad_logical_h(),
                            &opts,
                            sx / cv_w * 960.0,
                            sy / cv_w * 960.0,
                        );
                        let bounds = (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
                        let scale = self.cad_scale_len();
                        if (bounds.2 - bounds.0) * scale >= 1.0
                            && (bounds.3 - bounds.1) * scale >= 1.0
                        {
                            if self.cad_tool == CadTool::IgnoreZone {
                                // beta.35 框选忽略区：索引图/表格区不识别
                                self.ignore_zones.push(bounds);
                                self.sync_sheet_scopes_into_doc();
                                self.is_dirty = true;
                                self.geo_candidates.clear();
                                self.geo_scanned_for = None;
                                self.status_text = format!(
                                    "已框选忽略区（{:.1}×{:.1}m，共{}区）：区内构件/GZ标注不识别不算量，随图纸保存；点「清除忽略区」恢复",
                                    (bounds.2 - bounds.0) * scale,
                                    (bounds.3 - bounds.1) * scale,
                                    self.ignore_zones.len()
                                );
                            } else {
                                let name = format!("框选{}", self.sheet_scopes.len() + 1);
                                self.sheet_scopes
                                    .push(SheetScope::manual(name.clone(), bounds));
                                self.active_scope = Some(self.sheet_scopes.len() - 1);
                                // beta.27 框选幅同样按图名楼层整图层高表预填
                                let storey_note =
                                    self.prefill_storey_heights(self.active_scope, true);
                                let sc = &self.sheet_scopes[self.sheet_scopes.len() - 1];
                                self.scope_floor_input = sc.floor.clone();
                                self.scope_height_input = sc
                                    .storey_height_m
                                    .map(|v| format!("{v}"))
                                    .unwrap_or_default();
                                self.scope_floor_count_input =
                                    sc.floor_count.map(|v| format!("{v}")).unwrap_or_default();
                                // 框选分幅随图纸存入工程，保存后重开保留
                                self.sync_sheet_scopes_into_doc();
                                self.is_dirty = true;
                                self.geo_candidates.clear();
                                self.geo_scanned_for = None;
                                // 第3批：成框后自动退出框选回拾取，
                                // 并按新图幅复位画布（缩放1/平移清零）
                                self.cad_tool = CadTool::Pick;
                                self.cad_zoom = 1.0;
                                self.cad_pan_x = 0.0;
                                self.cad_pan_y = 0.0;
                                self.cad_focus_bounds = None;
                                self.pick_wall_cache = None;
                                self.picked_wall = None;
                                self.status_text = format!(
                                    "已框选分幅「{name}」（{:.1}×{:.1}m）：几何识别/自动算量只算此范围；在分幅栏核对楼层与层高后算量；已自动退出框选回到拾取（拖动平移不会再框出新图幅，删幅点「删除当前框选图幅」）{}",
                                    (bounds.2 - bounds.0) * scale,
                                    (bounds.3 - bounds.1) * scale,
                                    if storey_note.is_empty() {
                                        String::new()
                                    } else {
                                        format!("；{storey_note}")
                                    }
                                );
                            }
                        } else {
                            self.status_text = "框选范围太小（<1m），请拖拽框住一幅平面".into();
                        }
                        self.cad_view_changed();
                        self.rerender_cad_preview();
                    }
                } else if was_drag {
                    self.rerender_cad_preview(); // 松手全量渲染（徽章/抗锯齿恢复）
                } else {
                    self.pick_cad_at(sx, sy);
                }
            }
            AppMsg::CadKey(action) => {
                self.apply_cad_key(action);
            }
            AppMsg::SetCadCategoryFilter(cat) => {
                self.cad_category_filter = cat;
                self.rerender_cad_preview();
                self.status_text = match cat {
                    Some(c) => {
                        let n = self.cad_category_component_count(c);
                        if n == 0 {
                            format!(
                                "只看{}：无{}构件（按钮数字为构件数，未识别时先几何识别），请查图层指认/天正代理实体；其余类别已压到35%亮度",
                                c.label(),
                                c.label()
                            )
                        } else {
                            format!(
                                "只看{}（{n}个构件）：其余类别降到35%亮度不隐藏，点「全部」恢复",
                                c.label()
                            )
                        }
                    }
                    None => "已显示全部类别（墙橙/柱品红/梁蓝/门窗绿）".into(),
                };
            }
            AppMsg::GenerateComponentRows => {
                self.auto_preview = Some((self.auto_preview_text(false), false));
            }
            AppMsg::ScanRebarAnnotations => {
                self.scan_rebar_annotations();
                self.rebar_selected = None;
                self.rerender_cad_preview();
            }
            AppMsg::RunOcr => {
                // beta.13 系统 OCR：取当前图纸底图 PNG，后台识别
                let png = self
                    .cad_doc
                    .as_ref()
                    .and_then(|c| c.underlay.as_ref())
                    .map(|u| u.png_bytes());
                match png {
                    Some(Ok(bytes)) => {
                        self.status_text =
                            "系统 OCR 识别中…（Windows.Media.Ocr，底图较大时需数秒）".into();
                        context.spawn_background(move |_| AppMsg::OcrDone(ocr::ocr_png(&bytes)));
                    }
                    Some(Err(e)) => self.status_text = format!("OCR 失败：{e}"),
                    None => {
                        self.status_text =
                            "当前图纸无图片底图，无需 OCR；扫描图请先导入 PNG/JPG 或扫描 PDF 作底图"
                                .into()
                    }
                }
            }
            AppMsg::OcrDone(Err(e)) => {
                self.status_text = format!("OCR 失败：{e}");
                log_line(&format!("OCR 失败: {e}"));
            }
            AppMsg::OcrDone(Ok(lines)) => {
                // 像素坐标 → 世界坐标（底图 bounds，y 翻转），写入 text_items
                let mut added = 0usize;
                if let Some(cad) = &mut self.cad_doc {
                    if let Some(u) = &cad.underlay {
                        let (bx0, by0, bx1, by1) = u.bounds;
                        let (wp, hp) = (u.width_px.max(1) as f64, u.height_px.max(1) as f64);
                        cad.text_items.retain(|t| t.layer != "OCR文字");
                        for l in &lines {
                            let cx = l.x + l.w / 2.0;
                            let cy = l.y + l.h / 2.0;
                            cad.text_items.push(CadTextItem {
                                layer: "OCR文字".into(),
                                text: l.text.clone(),
                                x: bx0 + cx / wp * (bx1 - bx0),
                                y: by1 - cy / hp * (by1 - by0),
                                block_instance: None,
                            });
                            added += 1;
                        }
                    }
                }
                if added > 0 {
                    self.persist_active_cad_into_doc();
                    self.is_dirty = true;
                    self.scan_rebar_annotations();
                    self.rebar_selected = None;
                    self.rerender_cad_preview();
                    self.status_text = format!(
                        "系统 OCR 识别 {added} 行文字已写入图纸（图层 OCR文字，随工程保存）；{}",
                        self.status_text
                    );
                    log_line(&format!("OCR 识别 {added} 行"));
                } else {
                    self.status_text =
                        "系统 OCR 未识别到文字：请确认底图清晰、方向正确，或继续手动描量".into();
                }
            }
            AppMsg::ExportDiagnostics => {
                let text = self.diagnostics_text();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导出诊断包")
                        .add_filter("文本", &["txt"])
                        .set_file_name(format!(
                            "songshu-qto-诊断-{}.txt",
                            env!("CARGO_PKG_VERSION")
                        ))
                        .save_file();
                    match picked {
                        Some(path) => match std::fs::write(&path, text) {
                            Ok(_) => AppMsg::XlsxExported(Ok(path)),
                            Err(e) => AppMsg::XlsxExported(Err(format!("诊断导出失败：{e}"))),
                        },
                        None => AppMsg::XlsxExported(Err("已取消导出诊断包".into())),
                    }
                });
            }
            AppMsg::LocateRebarAnnotation(i) => {
                if let Some(ann) = self.rebar_annotations.get(i).cloned() {
                    self.rebar_selected = Some(i);
                    self.geo_selected = None;
                    if let Some(cad) = &self.cad_doc {
                        let view = cad.effective_view_bounds();
                        let span = ((view.2 - view.0).max(view.3 - view.1) * 0.18).max(1.0);
                        self.cad_focus_bounds = Some((
                            ann.x - span / 2.0,
                            ann.y - span / 2.0,
                            ann.x + span / 2.0,
                            ann.y + span / 2.0,
                        ));
                    }
                    self.cad_zoom = 1.0;
                    self.cad_pan_x = 0.0;
                    self.cad_pan_y = 0.0;
                    self.cad_view_changed();
                    self.rerender_cad_preview();
                    self.status_text = format!(
                        "已定位平法标注 #{}「{}」[{}]（画布红色菱形标记）",
                        i + 1,
                        ann.raw,
                        ann.layer
                    );
                }
            }
            AppMsg::ToggleRebarChecked(i) => {
                if let Some(c) = self.rebar_checked.get_mut(i) {
                    *c = !*c;
                }
                self.rerender_cad_preview();
            }
            AppMsg::SetAllRebarChecked(on) => {
                for c in &mut self.rebar_checked {
                    *c = on;
                }
            }
            AppMsg::ConfirmGenerateRebarRows => self.generate_rebar_rows(),
            AppMsg::CloseRebarPanel => {
                self.rebar_annotations.clear();
                self.rebar_checked.clear();
                self.rebar_scanned_for = None;
                self.rebar_selected = None;
                self.rerender_cad_preview();
            }
            AppMsg::ScanGeometry => {
                self.mark_cad_stale_from(3);
                self.scan_geometry();
                self.rerender_cad_preview();
            }
            AppMsg::LocateGeoCandidate(i) => {
                if let Some(c) = self.geo_candidates.get(i).cloned() {
                    self.geo_selected = Some(i);
                    self.rebar_selected = None;
                    if let Some(cad) = &self.cad_doc {
                        let view: (f64, f64, f64, f64) = cad.effective_view_bounds();
                        let min_span: f64 =
                            ((view.2 - view.0).max(view.3 - view.1) * 0.12).max(1.0);
                        self.cad_focus_bounds = Some(pad_bounds(c.bounds, 0.35, min_span));
                    }
                    if !c.layer.trim().is_empty() {
                        self.cad_highlight_layer = Some(c.layer.clone());
                    }
                    self.cad_zoom = 1.0;
                    self.cad_pan_x = 0.0;
                    self.cad_pan_y = 0.0;
                    self.cad_view_changed();
                    self.rerender_cad_preview();
                    let basis_txt = if c.kind == GeoKind::Wall {
                        let (_, bucket, basis) =
                            wall_bucket_basis(&c, &self.effective_assignments());
                        format!("；材质判定：{bucket}（依据：{basis}）")
                    } else {
                        String::new()
                    };
                    self.status_text = format!(
                        "已定位几何候选 #{} {}「{}」[{}] 置信度{:.0}%{basis_txt}（画布红色菱形标记，已缩放至候选范围）",
                        i + 1,
                        c.kind.label(),
                        c.label,
                        c.layer,
                        c.confidence * 100.0
                    );
                }
            }
            AppMsg::ToggleGeoChecked(i) => {
                self.mark_cad_stale_from(3);
                if let Some(c) = self.geo_checked.get_mut(i) {
                    *c = !*c;
                    let now_checked = *c;
                    // 记录勾选反馈（勾选=接受、取消=拒绝）到 settings 统计，
                    // 同一候选改主意只修正计数；据此微调下次默认勾选阈值
                    if self.geo_feedback_marks.len() != self.geo_candidates.len() {
                        self.geo_feedback_marks = vec![None; self.geo_candidates.len()];
                    }
                    if let Some(cand) = self.geo_candidates.get(i) {
                        let kind = cand.kind;
                        let previous = self.geo_feedback_marks.get(i).copied().flatten();
                        self.geo_feedback.record(kind, now_checked, previous);
                        if let Some(mark) = self.geo_feedback_marks.get_mut(i) {
                            *mark = Some(now_checked);
                        }
                        save_geo_feedback(&self.geo_feedback);
                        self.status_text = format!(
                            "几何候选 #{} {}已{}（反馈已记录；{}）",
                            i + 1,
                            kind.label(),
                            if now_checked { "接受" } else { "拒绝" },
                            self.geo_feedback.summary_text()
                        );
                    }
                }
                self.rerender_cad_preview();
            }
            AppMsg::SetAllGeoChecked(on) => {
                self.mark_cad_stale_from(3);
                for c in &mut self.geo_checked {
                    *c = on;
                }
                self.rerender_cad_preview();
            }
            AppMsg::ConfirmGenerateGeoRows => self.generate_geo_rows(),
            AppMsg::CloseGeoPanel => {
                self.geo_candidates.clear();
                self.geo_checked.clear();
                self.geo_scanned_for = None;
                self.geo_selected = None;
                self.rerender_cad_preview();
            }
            AppMsg::OpenLayerAssign => {
                if let Some(cad) = &self.cad_doc {
                    let mut list = preselect_assignments(cad);
                    // 已存指认覆盖预选（同名同类以用户确认过的为准）
                    for rec in &self.doc.layer_assignments {
                        if let Some(a) = list
                            .iter_mut()
                            .find(|a| a.name == rec.name && a.is_block == rec.is_block)
                        {
                            a.kind = AssignKind::from_label(&rec.kind);
                            a.confirmed = rec.confirmed;
                        }
                    }
                    self.layer_assignments = list;
                    self.show_layer_assign = true;
                    self.status_text =
                        "图层指认：按名称预选墙体/混凝土墙/柱/门窗/梁/家具/忽略，点类别按钮修正，确认后识别只在指认图层配对，混凝土墙单独计量".into();
                } else {
                    self.status_text = "请先导入图纸，再进行图层指认".into();
                }
            }
            AppMsg::CycleAssignKind(i) => {
                self.mark_cad_stale_from(1);
                if let Some(a) = self.layer_assignments.get_mut(i) {
                    let all = AssignKind::all();
                    let pos = all.iter().position(|k| *k == a.kind).unwrap_or(0);
                    a.kind = all[(pos + 1) % all.len()];
                    a.confirmed = false;
                }
            }
            AppMsg::ConfirmLayerAssign => {
                self.mark_cad_stale_from(1);
                for a in &mut self.layer_assignments {
                    a.confirmed = true;
                }
                self.doc.layer_assignments = self
                    .layer_assignments
                    .iter()
                    .map(|a| LayerAssignmentRecord {
                        name: a.name.clone(),
                        is_block: a.is_block,
                        kind: a.kind.label().to_string(),
                        confirmed: true,
                    })
                    .collect();
                self.is_dirty = true;
                self.show_layer_assign = false;
                self.status_text = format!(
                    "图层指认已确认并存入工程（{} 条）；重新几何识别将只在指认图层配对，家具/忽略层排除",
                    self.doc.layer_assignments.len()
                );
                self.scan_geometry();
                self.rerender_cad_preview();
            }
            AppMsg::CloseLayerAssign => {
                self.show_layer_assign = false;
            }
            AppMsg::ImportCadLayerLength(lname) => {
                // beta.19：墙层（含混凝土墙）禁止图层总长入表（双线约两倍）
                if classify_layer_category(&lname).is_wall() {
                    self.status_text =
                        "墙层不提供「+长度」：双线墙图层总长约为中心线两倍，请用自动算量/映射墙规则（中心线网络）"
                            .into();
                    return;
                }
                let scale = self.cad_scale_len();
                let d_id = self.active_drawing_id();
                if let Some((len_m, cnt)) = self
                    .cad_doc
                    .as_ref()
                    .and_then(|c| c.layers.get(&lname))
                    .map(|l| (l.total_length_raw * scale, l.entity_count))
                {
                    self.push_undo();
                    let m_id = self.next_measurement_id(&d_id);
                    let meas = MeasurementRecord {
                        id: m_id.clone(),
                        drawing_id: d_id.clone(),
                        layer: lname.clone(),
                        kind: MeasureKind::Length,
                        raw_value: len_m,
                        unit: "m".into(),
                        label: format!("{d_id} / {lname} / 线长({cnt}根)"),
                    };
                    self.doc.measurements.push(meas.clone());
                    let (pos, lvl, spec) = self.target_insert_pos_and_level();
                    self.doc.rows.insert(
                        pos,
                        CalcRow::item_from_measurement(
                            lvl,
                            spec,
                            format!(
                                "{}图层[{lname}]线长",
                                classify_layer_category(&lname).label()
                            ),
                            format!("{m_id}[{}]", meas.label),
                            "m",
                            "图纸关联-可定位",
                            &meas,
                        ),
                    );
                    self.selected_row_idx = Some(pos);
                    self.recalc_cache();
                    self.load_row_into_draft(pos);
                    self.focus_cad_layer(&lname.clone());
                    self.rerender_cad_preview();
                    self.status_text = format!("已入表并建立来源追溯: {}", meas.label);
                }
            }
            AppMsg::ImportCadClosedRegion(lname, ridx, combo) => {
                let scale = self.cad_scale_len();
                let d_id = self.active_drawing_id();
                let gno = self
                    .cad_doc
                    .as_ref()
                    .and_then(|c| region_global_number(c, &lname, ridx))
                    .unwrap_or(ridx + 1);
                if let Some((a, p)) = self
                    .cad_doc
                    .as_ref()
                    .and_then(|c| c.layers.get(&lname))
                    .and_then(|l| l.closed_regions.get(ridx))
                    .map(|r| (r.area_raw * scale * scale, r.perimeter_raw * scale))
                {
                    self.push_undo();
                    let m_area_id = self.next_measurement_id(&d_id);
                    let meas_area = MeasurementRecord {
                        id: m_area_id.clone(),
                        drawing_id: d_id.clone(),
                        layer: lname.clone(),
                        kind: MeasureKind::Area,
                        raw_value: a,
                        unit: "m²".into(),
                        label: format!("{d_id} / {lname} / 闭合#{gno} / 面积"),
                    };
                    self.doc.measurements.push(meas_area.clone());
                    let (mut pos, lvl, spec) = self.target_insert_pos_and_level();
                    if combo {
                        // 房间联动（core build_room_rows）：地面/踢脚/墙面三行
                        // 引用净高/踢脚高工程参数，找平层引用地面行变量联动
                        let floor_var = self.unique_var_name(&format!("S房间{d_id}_{gno}"), &[]);
                        let first_pos = pos;
                        let m_peri_id = self.next_measurement_id(&d_id);
                        let meas_peri = MeasurementRecord {
                            id: m_peri_id.clone(),
                            drawing_id: d_id.clone(),
                            layer: lname.clone(),
                            kind: MeasureKind::Length,
                            raw_value: p,
                            unit: "m".into(),
                            label: format!("{d_id} / {lname} / 闭合#{gno} / 周长"),
                        };
                        self.doc.measurements.push(meas_peri.clone());
                        let mut room_input = RoomLinkInput::new(
                            format!("房间({lname}#{gno})"),
                            meas_area.clone(),
                            meas_peri.clone(),
                        );
                        room_input.floor = self
                            .active_drawing_idx
                            .and_then(|i| self.doc.drawings.get(i))
                            .map(|d| d.floor.trim().to_string())
                            .unwrap_or_default();
                        room_input.storey_height_expr = self.param_ref("净高", "2.8");
                        room_input.skirting_height_expr = self.param_ref("踢脚高", "0.15");
                        room_input.door_width_m = self.doc.parameter_value("门宽").unwrap_or(0.9);
                        room_input.storey_height_m = self
                            .doc
                            .parameter_value("净高")
                            .or_else(|| self.doc.parameter_value("层高"));
                        room_input.skirting_height_m = self.doc.parameter_value("踢脚高");
                        match build_room_rows(lvl, &room_input) {
                            Ok(result) => {
                                for (ri, mut r) in result.rows.into_iter().enumerate() {
                                    if ri == 0 {
                                        r.var_name = floor_var.clone();
                                    }
                                    self.doc.rows.insert(pos, r);
                                    pos += 1;
                                }
                            }
                            Err(e) => {
                                self.status_text =
                                    format!("房间联动生成失败：{e}（已保留面积量测）");
                            }
                        }
                        self.doc.rows.insert(
                            pos,
                            CalcRow::item_from_measurement(
                                lvl,
                                Specialty::Decoration,
                                format!("房间地面找平层({lname}#{gno})"),
                                format!("{floor_var}[地面联动]*0.03[找平厚,请按实际改]"),
                                "m³",
                                "引用上方房间地面行联动",
                                &meas_area,
                            ),
                        );
                        pos = first_pos;
                    } else {
                        // beta.19：墙/柱闭合环 +面积 入表为截面×层高 m³
                        let hint = format!("{lname}#{gno}");
                        let row = self
                            .section_volume_row(lvl, spec, &lname, &meas_area, &hint)
                            .unwrap_or_else(|| {
                                CalcRow::item_from_measurement(
                                    lvl,
                                    spec,
                                    format!(
                                        "{}闭合面积({lname}#{gno})",
                                        classify_layer_category(&lname).label()
                                    ),
                                    format!("{m_area_id}[{}]", meas_area.label),
                                    "m²",
                                    "图纸关联-可定位",
                                    &meas_area,
                                )
                            });
                        self.doc.rows.insert(pos, row);
                    }
                    self.selected_row_idx = Some(pos);
                    self.recalc_cache();
                    self.load_row_into_draft(pos);
                    self.focus_cad_region(&lname.clone(), ridx);
                    self.rerender_cad_preview();
                    self.status_text = format!(
                        "已入表并建立来源追溯: {}（画布红色徽章 #{gno} 即此部位）",
                        meas_area.label
                    );
                }
            }
            AppMsg::ImportCadBlockCount(lname, bname) => {
                let d_id = self.active_drawing_id();
                // 按排除集后的有效计数入表（count_blocks）
                let eff = self
                    .cad_doc
                    .as_ref()
                    .map(|c| count_blocks(c, &self.cad_excluded_blocks))
                    .and_then(|v| v.into_iter().find(|b| b.layer == lname && b.name == bname));
                if let Some(bc) = eff.filter(|b| b.count > 0) {
                    let n = bc.count;
                    self.push_undo();
                    let m_id = self.next_measurement_id(&d_id);
                    let meas = MeasurementRecord {
                        id: m_id.clone(),
                        drawing_id: d_id.clone(),
                        layer: lname.clone(),
                        kind: MeasureKind::Count,
                        raw_value: n as f64,
                        unit: "个".into(),
                        label: format!("{d_id} / {lname} / 图块[{bname}]"),
                    };
                    self.doc.measurements.push(meas.clone());
                    let (pos, lvl, spec) = self.target_insert_pos_and_level();
                    self.doc.rows.insert(
                        pos,
                        CalcRow::item_from_measurement(
                            lvl,
                            spec,
                            format!("{}图块[{bname}]", classify_layer_category(&lname).label()),
                            format!("{m_id}[{}]", meas.label),
                            "个",
                            "图纸关联-可定位",
                            &meas,
                        ),
                    );
                    self.selected_row_idx = Some(pos);
                    self.recalc_cache();
                    self.load_row_into_draft(pos);
                    self.focus_cad_layer(&lname.clone());
                    self.rerender_cad_preview();
                    self.status_text = format!("已入表并建立来源追溯: {}", meas.label);
                }
            }
            // ---------- beta.3 计算书 ----------
            AppMsg::EditRowSearch(s) => {
                self.row_search = s;
                self.table_page = 0;
            }
            AppMsg::SetRowStatusFilter(f) => {
                self.row_status_filter = f;
                self.table_page = 0;
            }
            AppMsg::SetRowReviewStatus(idx, st) => {
                if let Some(row) = self.doc.rows.get_mut(idx) {
                    if row.locked {
                        self.status_text = format!("行「{}」已锁定，先解锁再改状态", row.name);
                    } else if row.kind == RowKind::Item {
                        row.review_status = st;
                        // beta.9 只有手动覆盖档置 manual_override，
                        // 其余状态一律清（旧版待核对不清，有效状态
                        // 仍显手动覆盖、fx 双高亮）
                        row.manual_override = st == ReviewStatus::ManualOverride;
                        self.is_dirty = true;
                        self.status_text =
                            format!("行「{}」状态已设为「{}」", row.name, st.label());
                    }
                }
            }
            AppMsg::ToggleRowLocked(idx) => {
                if let Some(row) = self.doc.rows.get_mut(idx) {
                    row.locked = !row.locked;
                    self.is_dirty = true;
                    self.status_text = if row.locked {
                        format!("行「{}」已锁定（不可编辑/删除，重导不静默覆盖）", row.name)
                    } else {
                        format!("行「{}」已解锁", row.name)
                    };
                }
            }
            AppMsg::RunFormulaCheck => {
                self.run_formula_check();
            }
            AppMsg::LocateIssue(i) => {
                if let Some(issue) = self.check_issues.get(i).cloned() {
                    match issue.row_index {
                        Some(idx) if idx < self.doc.rows.len() => {
                            self.locate_row_in_table(idx);
                            self.status_text = format!(
                                "已定位到第 {} 行「{}」：{}",
                                idx + 1,
                                self.doc.rows[idx].name,
                                issue.message
                            );
                        }
                        _ => {
                            self.status_text = format!("该问题与具体行无关：{}", issue.message);
                        }
                    }
                }
            }
            AppMsg::SaveCurrentFormulaAsTemplate => {
                match self
                    .selected_row_idx
                    .and_then(|i| self.doc.rows.get(i))
                    .cloned()
                {
                    Some(row) if row.kind == RowKind::Item && !row.formula.trim().is_empty() => {
                        let tpl = CustomTemplate {
                            id: format!("T{:02}", self.doc.custom_templates.len() + 1),
                            name: if row.name.trim().is_empty() {
                                "自定义模板".into()
                            } else {
                                row.name.clone()
                            },
                            specialty: row.specialty,
                            scope: format!("由计算行「{}」保存", row.name),
                            assumptions: vec!["公式原样保存，参数为字面值，使用前请核对".into()],
                            version: "1.0".into(),
                            unit: row.unit.clone(),
                            formula_template: row.formula.clone(),
                            params: parse_params_from_formula(&row.formula),
                            note: row.note.clone(),
                        };
                        match tpl.validate() {
                            Ok(()) => {
                                self.push_undo();
                                let name = tpl.name.clone();
                                self.doc.custom_templates.push(tpl);
                                self.status_text = format!(
                                    "已保存自定义模板「{name}」v1.0（右侧公式模板面板可应用，随 .gcsp 保存）"
                                );
                            }
                            Err(e) => {
                                self.status_text = e;
                            }
                        }
                    }
                    _ => {
                        self.status_text = "请先选中一行带公式的明细，再保存为自定义模板".into();
                    }
                }
            }
            AppMsg::ApplyCustomTemplate(i) => {
                if let Some(tpl) = self.doc.custom_templates.get(i).cloned() {
                    self.push_undo();
                    let (mut pos, lvl, _) = self.target_insert_pos_and_level();
                    let rows = tpl.build_rows(lvl, &[]);
                    let cnt = rows.len();
                    for r in rows {
                        self.doc.rows.insert(pos, r);
                        pos += 1;
                    }
                    let last = pos.saturating_sub(1);
                    self.selected_row_idx = Some(last);
                    self.recalc_cache();
                    self.load_row_into_draft(last);
                    self.tab = WorkspaceTab::TreeTable;
                    self.status_text = format!(
                        "已应用自定义模板「{}」v{}，插入 {cnt} 行（状态：仅公式可推导）",
                        tpl.name,
                        tpl.metadata().version
                    );
                }
            }

            // ---------- beta.3 图纸 ----------
            AppMsg::SetCadTool(tool) => {
                self.cad_tool = tool;
                self.cad_measure_first = None;
                if tool != CadTool::MeasurePolygon {
                    self.cad_poly_pts.clear();
                }
                self.status_text = match tool {
                    CadTool::Pick => {
                        "工具：拾取（点一笔墙只选一段，右栏墙段卡填墙高/墙厚确认；量面积用「点选面积」）"
                            .into()
                    }
                    CadTool::MeasureLength => {
                        "工具：测长（依次点两点，自动吸附端点/交点/圆心）".into()
                    }
                    CadTool::MeasureArea => "工具：点选面积（点在闭合环内部）".into(),
                    CadTool::MeasurePolygon => {
                        "工具：描面积（依次点多边形顶点，点「完成描面积」算面积；扫描 PDF 手动量测用）"
                            .into()
                    }
                    CadTool::BlockExclude => {
                        "工具：图块排除（点图块实例排除/恢复，计数按有效数入表）".into()
                    }
                    CadTool::ScopeSelect => {
                        "工具：分幅框选（拖拽框住一幅平面，识别/算量只算框内）".into()
                    }
                    CadTool::IgnoreZone => {
                        "工具：框选忽略（拖拽框住索引图/表格区，区内不识别不算量）".into()
                    }
                };
            }
            AppMsg::ClearPendingMeasure => {
                self.cad_pending = None;
                self.cad_measure_first = None;
                self.status_text = "已清除待确认量测".into();
            }
            AppMsg::ConfirmPendingToTable => {
                if let Some(p) = self.cad_pending.take() {
                    let d_id = self.active_drawing_id();
                    self.push_undo();
                    let (meas, existed) = self.upsert_measurement(
                        &d_id,
                        &p.layer,
                        p.kind,
                        p.value,
                        &p.unit,
                        p.label.clone(),
                    );
                    // 已有同来源行则只更新量测值，不重复建行
                    if existed
                        && self
                            .doc
                            .rows
                            .iter()
                            .any(|r| r.source_measurement_id.as_deref() == Some(meas.id.as_str()))
                    {
                        self.recalc_cache();
                        self.status_text = format!(
                            "量测已更新（同来源行已存在，未重复建行）: {} = {} {}",
                            meas.label,
                            fmt_qty(meas.raw_value, self.doc.total_decimals),
                            meas.unit
                        );
                    } else {
                        let (pos, lvl, spec) = self.target_insert_pos_and_level();
                        // beta.19：墙/柱闭合环截面×层高 m³ 优先（手动拾取
                        // 不再出 m² 砌体）；其余有匹配映射时按映射生成
                        let mut map_err: Option<String> = None;
                        let row = match self.section_volume_row(lvl, spec, &p.layer, &meas, &p.name)
                        {
                            Some(row) => row,
                            None => match self
                                .doc
                                .find_mapping(&p.layer, p.block_name.as_deref())
                                .cloned()
                            {
                                Some(rule) => {
                                    let mut row = match rule.build_row(lvl, &meas) {
                                        Ok(r) => r,
                                        Err(e) => {
                                            // 占位类型不匹配：报错并回退量测行，不生成 0 行
                                            map_err = Some(e);
                                            CalcRow::item_from_measurement(
                                                lvl,
                                                spec,
                                                p.name.clone(),
                                                format!("{}[{}]", meas.id, meas.label),
                                                p.unit.clone(),
                                                "图纸关联-可定位（映射未应用，见状态栏）",
                                                &meas,
                                            )
                                        }
                                    };
                                    // 门窗樘数映射套到面积/长度量测时 {COUNT} 会渲染为 0：
                                    // 改为 1 樘占位并注明规格请按实际改，不生成面积结算
                                    if rule.unit.trim() == "樘" && meas.kind != MeasureKind::Count
                                    {
                                        row.formula = "1[樘,规格请按实际改]".into();
                                        row.unit = "樘".into();
                                        row.note = format!(
                                            "{}；门窗按规格以樘计量（如 900×2100），量测面积仅供墙体扣减不作结算",
                                            row.note
                                        );
                                    }
                                    row
                                }
                                None => CalcRow::item_from_measurement(
                                    lvl,
                                    spec,
                                    p.name.clone(),
                                    format!("{}[{}]", meas.id, meas.label),
                                    p.unit.clone(),
                                    "图纸关联-可定位",
                                    &meas,
                                ),
                            },
                        };
                        self.doc.rows.insert(pos, row);
                        self.selected_row_idx = Some(pos);
                        self.recalc_cache();
                        self.load_row_into_draft(pos);
                        self.status_text = match &map_err {
                            Some(e) => format!(
                                "映射未应用：{e}；已按量测本身入表 {} = {} {}",
                                meas.label,
                                fmt_qty(meas.raw_value, self.doc.total_decimals),
                                meas.unit
                            ),
                            None => format!(
                                "已确认入表并建立来源追溯: {} = {} {}（状态：待核对）",
                                meas.label,
                                fmt_qty(meas.raw_value, self.doc.total_decimals),
                                meas.unit
                            ),
                        };
                    }
                } else {
                    self.status_text = "暂无待确认量测：先用拾取/测长/点选面积在图纸上取量".into();
                }
            }
            AppMsg::FocusUncertain(i) => {
                if let Some(item) = self.cad_uncertain_cache.get(i).cloned() {
                    if let Some(b) = item.bounds {
                        let view = self
                            .cad_doc
                            .as_ref()
                            .map(|c| c.effective_view_bounds())
                            .unwrap_or(b);
                        let min_span = ((view.2 - view.0).max(view.3 - view.1) * 0.12).max(1.0);
                        self.cad_focus_bounds = Some(pad_bounds(b, 0.35, min_span));
                        self.cad_zoom = 1.0;
                        self.cad_pan_x = 0.0;
                        self.cad_pan_y = 0.0;
                        self.cad_view_changed();
                    } else if let Some(layer) = &item.layer {
                        self.focus_cad_layer(&layer.clone());
                    }
                    if let Some(layer) = &item.layer {
                        self.cad_highlight_layer = Some(layer.clone());
                    }
                    self.rerender_cad_preview();
                    self.status_text = format!("待确认[{}]：{}", item.kind.label(), item.message);
                }
            }
            AppMsg::EditDrawingMeta(field, val) => {
                if let Some(idx) = self.active_drawing_idx {
                    if let Some(drw) = self.doc.drawings.get_mut(idx) {
                        match field {
                            0 => drw.building = val,
                            1 => drw.floor = val,
                            2 => drw.discipline = val,
                            3 => drw.sheet_no = val,
                            _ => drw.revision = val,
                        }
                        self.is_dirty = true;
                    }
                }
            }
            AppMsg::SaveLayerAsMapping(lname) => {
                if self.doc.mappings.iter().any(|m| m.layer_pattern == lname) {
                    self.status_text =
                        format!("图层 [{lname}] 已有映射模板（映射模板弹窗可删除后重存）");
                } else {
                    self.push_undo();
                    let cat = classify_layer_category(&lname);
                    // 默认映射与结算口径同步：墙/柱/梁混凝土 m³、
                    // 门窗按规格以樘计量（不按面积），其余按面积 m²
                    let (item_name, unit, formula_template, note): (&str, &str, &str, String) =
                        match cat {
                            ComponentCategory::ConcreteWall => (
                                "混凝土墙体积",
                                "m³",
                                "{LEN}[墙长]*3.0[层高,请按实际改]*0.2[墙厚,请按实际改]",
                                format!(
                                    "由图层 [{lname}] 保存；混凝土墙按 m³（中心线长×层高×墙厚，洞口请另行扣减；抹灰为 m² 另建行）"
                                ),
                            ),
                            ComponentCategory::Wall => (
                                "墙体砌筑体积",
                                "m³",
                                "{LEN}[墙长]*3.0[层高,请按实际改]*0.24[墙厚,请按实际改]",
                                format!(
                                    "由图层 [{lname}] 保存；墙砌筑按 m³（长×层高×墙厚，洞口请另行扣减；抹灰为 m² 另建行）"
                                ),
                            ),
                            ComponentCategory::Column => (
                                "柱混凝土体积",
                                "m³",
                                "{AREA}[柱截面]*3.0[柱高按层高,请按实际改]",
                                format!(
                                    "由图层 [{lname}] 保存；柱混凝土按 m³（截面×柱高；柱模板为 m² 另建行）"
                                ),
                            ),
                            ComponentCategory::Beam => (
                                "梁混凝土体积",
                                "m³",
                                "{LEN}[梁长]*0.25[梁宽,请按实际改]*0.5[梁高,请按实际改]",
                                format!("由图层 [{lname}] 保存；梁混凝土按 m³（长×宽×高）"),
                            ),
                            ComponentCategory::DoorWindow => (
                                "门窗樘数（规格请按实际改）",
                                "樘",
                                "{COUNT}[樘数]",
                                format!(
                                    "由图层 [{lname}] 保存；门窗按规格尺寸以樘计量（如 900×2100），不按面积结算，规格请在名称/备注按实际改"
                                ),
                            ),
                            _ => (
                                "面积工程量",
                                "m²",
                                "{AREA}[面积]",
                                format!("由图层 [{lname}] 保存；按面积 m² 计量"),
                            ),
                        };
                    self.doc.mappings.push(MappingRule {
                        id: format!("MAP{:02}", self.doc.mappings.len() + 1),
                        layer_pattern: lname.clone(),
                        block_pattern: String::new(),
                        category: cat.label().into(),
                        specialty: Specialty::Civil,
                        item_name: item_name.into(),
                        unit: unit.into(),
                        formula_template: formula_template.into(),
                        note,
                    });
                    self.status_text = format!(
                        "已把图层 [{lname}] 存为映射模板（{}→{}，单位 {}），点「按映射批量生成」应用到当前图纸",
                        cat.label(),
                        item_name,
                        unit
                    );
                }
            }
            AppMsg::DeleteMapping(i) => {
                if i < self.doc.mappings.len() {
                    self.push_undo();
                    let removed = self.doc.mappings.remove(i);
                    self.status_text = format!(
                        "已删除映射模板 [{}] {}",
                        removed.layer_pattern, removed.item_name
                    );
                }
            }
            AppMsg::ApplyMappings => {
                let Some(cad) = self.cad_doc.clone() else {
                    self.status_text = "请先导入图纸，再按映射批量生成".into();
                    return;
                };
                if self.doc.mappings.is_empty() {
                    self.status_text = "暂无映射模板：先在图层行点「存映射」".into();
                    return;
                }
                let scale = self.cad_scale_len();
                let d_id = self.active_drawing_id();
                let mappings = self.doc.mappings.clone();
                self.push_undo();
                let (mut pos, lvl, _) = self.target_insert_pos_and_level();
                let (mut made, mut skipped) = (0usize, 0usize);
                let mut map_errors: Vec<String> = Vec::new();
                for rule in &mappings {
                    for (lname, stat) in &cad.layers {
                        if stat.semantic != LayerSemantic::Quantifiable {
                            continue;
                        }
                        if !rule.matches(lname, None) && rule.block_pattern.trim().is_empty() {
                            continue;
                        }
                        // 图块映射：按有效计数生成一行
                        if !rule.block_pattern.trim().is_empty() {
                            if let Some(bc) = self
                                .cad_block_counts_cache
                                .iter()
                                .find(|b| {
                                    &b.layer == lname
                                        && rule.matches(lname, Some(&b.name))
                                        && b.count > 0
                                })
                                .cloned()
                            {
                                let label = format!("{d_id} / {lname} / 图块[{}]", bc.name);
                                let (meas, existed) = self.upsert_measurement(
                                    &d_id,
                                    lname,
                                    MeasureKind::Count,
                                    bc.count as f64,
                                    "个",
                                    label,
                                );
                                if existed
                                    && self.doc.rows.iter().any(|r| {
                                        r.source_measurement_id.as_deref() == Some(meas.id.as_str())
                                    })
                                {
                                    skipped += 1;
                                } else {
                                    match rule.build_row(lvl, &meas) {
                                        Ok(row) => {
                                            self.doc.rows.insert(pos, row);
                                            pos += 1;
                                            made += 1;
                                        }
                                        Err(e) => map_errors.push(e),
                                    }
                                }
                            }
                            continue;
                        }
                        // 门窗樘数映射：闭合环按规格宽分组计数生成樘行，
                        // 不生成面积行（洞口面积仅供墙体扣减，不作结算）
                        if (rule.unit.trim() == "樘" || rule.category.contains("门窗"))
                            && !stat.closed_regions.is_empty()
                        {
                            let kind = door_window_kind_label(lname, None);
                            let (height_param, height_default_mm): (&str, i64) = if kind == "窗" {
                                ("窗高", 1500)
                            } else {
                                ("门高", 2100)
                            };
                            let (height_mm, height_is_placeholder) = spec_height_mm(
                                self.doc.parameter_value(height_param),
                                height_default_mm,
                            );
                            let widths: Vec<f64> = stat
                                .closed_regions
                                .iter()
                                .map(|reg| {
                                    (reg.bounds.2 - reg.bounds.0)
                                        .abs()
                                        .max((reg.bounds.3 - reg.bounds.1).abs())
                                        * scale
                                })
                                .collect();
                            for (spec_w, cnt, _w_min, _w_max) in group_spec_widths(&widths) {
                                if made >= 200 {
                                    break;
                                }
                                let spec_txt = if spec_w > 0 {
                                    format!("{spec_w}×{height_mm}")
                                } else {
                                    format!("规格待定（宽未知×{height_mm}）")
                                };
                                let label =
                                    format!("{d_id} / {lname} / {kind}{spec_txt}个数（映射）");
                                let (meas, existed) = self.upsert_measurement(
                                    &d_id,
                                    lname,
                                    MeasureKind::Count,
                                    cnt as f64,
                                    "樘",
                                    label,
                                );
                                if existed
                                    && self.doc.rows.iter().any(|r| {
                                        r.source_measurement_id.as_deref() == Some(meas.id.as_str())
                                    })
                                {
                                    skipped += 1;
                                } else {
                                    let mut row = match rule.build_row(lvl, &meas) {
                                        Ok(r) => r,
                                        Err(e) => {
                                            map_errors.push(e);
                                            continue;
                                        }
                                    };
                                    row.name = format!("{kind} {spec_txt}");
                                    row.unit = "樘".into();
                                    row.note = format!(
                                        "{}；按规格以樘计量，高 {}mm{}，请按实际改",
                                        row.note,
                                        height_mm,
                                        if height_is_placeholder {
                                            "为占位"
                                        } else {
                                            "取工程参数"
                                        }
                                    );
                                    self.doc.rows.insert(pos, row);
                                    pos += 1;
                                    made += 1;
                                }
                            }
                            continue;
                        }
                        // beta.19 评审：墙规则调墙中心线网络（不再把闭合环
                        // 面积套进 {LEN} 生成 0，也不取图层双线总长）
                        if classify_layer_category(lname).is_wall() || rule.category.contains('墙')
                        {
                            let (scoped, _scope) =
                                self.scoped_cad().unwrap_or_else(|| (cad.clone(), None));
                            let assignments = self.effective_assignments();
                            let cands = detect_geometry_candidates_assigned(&scoped, &assignments);
                            let walls: Vec<GeoCandidate> = cands
                                .iter()
                                .filter(|c| {
                                    c.kind == GeoKind::Wall
                                        && &c.layer == lname
                                        && (c.confidence >= 0.60
                                            || (classify_layer_category(&c.layer).is_wall()
                                                && c.confidence >= 0.50))
                                })
                                .cloned()
                                .collect();
                            let openings: Vec<GeoCandidate> = cands
                                .iter()
                                .filter(|c| matches!(c.kind, GeoKind::Door | GeoKind::Window))
                                .cloned()
                                .collect();
                            let columns: Vec<GeoCandidate> = cands
                                .iter()
                                .filter(|c| c.kind == GeoKind::Column)
                                .cloned()
                                .collect();
                            let storey_h = self
                                .doc
                                .parameter_value("层高")
                                .filter(|v| v.is_finite() && *v > 0.0)
                                .unwrap_or(3.0);
                            let network =
                                build_wall_network(&scoped, &walls, &openings, &columns, storey_h);
                            if network.by_thickness.is_empty() {
                                map_errors.push(format!(
                                    "映射[{lname}]墙中心线网络无墙段（未识别到双线墙），未生成砌体行"
                                ));
                            }
                            let mut deduct_left =
                                network.opening_deduction_m3 + network.column_overlap_deduction_m3;
                            for (thick, len) in &network.by_thickness {
                                if made >= 200 {
                                    break;
                                }
                                let label = format!(
                                    "{d_id} / {lname} / 墙中心线长{:.0}厚（映射）",
                                    thick * 1000.0
                                );
                                let (meas, existed) = self.upsert_measurement(
                                    &d_id,
                                    lname,
                                    MeasureKind::Length,
                                    *len,
                                    "m",
                                    label,
                                );
                                if existed
                                    && self.doc.rows.iter().any(|r| {
                                        r.source_measurement_id.as_deref() == Some(meas.id.as_str())
                                    })
                                {
                                    skipped += 1;
                                    continue;
                                }
                                let h = self.param_ref("层高", "3.0[层高,请按实际改]");
                                let deduct = if deduct_left > 1e-9 {
                                    let d = deduct_left;
                                    deduct_left = 0.0;
                                    format!("-{d:.3}[扣洞口/柱重叠]")
                                } else {
                                    String::new()
                                };
                                let mut row = CalcRow::item_from_measurement(
                                    lvl,
                                    rule.specialty,
                                    if rule.item_name.trim().is_empty() {
                                        format!("{:.0}厚 砌体墙", thick * 1000.0)
                                    } else {
                                        format!(
                                            "{}（{:.0}厚）",
                                            rule.item_name.trim(),
                                            thick * 1000.0
                                        )
                                    },
                                    format!(
                                        "{}[墙中心线长]*{h}[层高]*{thick}[墙厚实测]{deduct}",
                                        meas.id
                                    ),
                                    "m³",
                                    format!(
                                        "{}；映射墙规则走中心线网络（交点延伸/跨洞连通，扣洞口与柱重叠），墙长非图层双线总长",
                                        rule.note
                                    ),
                                    &meas,
                                );
                                row.review_status = ReviewStatus::Pending;
                                self.doc.rows.insert(pos, row);
                                pos += 1;
                                made += 1;
                            }
                            continue;
                        }
                        // 闭合环面积逐环生成（上限保护，避免一次生成数千行卡死）
                        for (ri, reg) in stat.closed_regions.iter().enumerate() {
                            if made >= 200 {
                                break;
                            }
                            let gno = region_global_number(&cad, lname, ri).unwrap_or(ri + 1);
                            let label = format!("{d_id} / {lname} / 闭合#{gno} / 面积");
                            let (meas, existed) = self.upsert_measurement(
                                &d_id,
                                lname,
                                MeasureKind::Area,
                                reg.area_raw * scale * scale,
                                "m²",
                                label,
                            );
                            if existed
                                && self.doc.rows.iter().any(|r| {
                                    r.source_measurement_id.as_deref() == Some(meas.id.as_str())
                                })
                            {
                                skipped += 1;
                            } else {
                                match rule.build_row(lvl, &meas) {
                                    Ok(row) => {
                                        self.doc.rows.insert(pos, row);
                                        pos += 1;
                                        made += 1;
                                    }
                                    Err(e) => map_errors.push(e),
                                }
                            }
                        }
                        // 无闭合环时按图层线长生成（墙层已在上方走中心线网络）
                        if stat.closed_regions.is_empty()
                            && stat.total_length_raw * scale > 1e-4
                            && made < 200
                        {
                            let label = format!("{d_id} / {lname} / 线长({}根)", stat.entity_count);
                            let (meas, existed) = self.upsert_measurement(
                                &d_id,
                                lname,
                                MeasureKind::Length,
                                stat.total_length_raw * scale,
                                "m",
                                label,
                            );
                            if existed
                                && self.doc.rows.iter().any(|r| {
                                    r.source_measurement_id.as_deref() == Some(meas.id.as_str())
                                })
                            {
                                skipped += 1;
                            } else {
                                match rule.build_row(lvl, &meas) {
                                    Ok(row) => {
                                        self.doc.rows.insert(pos, row);
                                        pos += 1;
                                        made += 1;
                                    }
                                    Err(e) => map_errors.push(e),
                                }
                            }
                        }
                    }
                }
                if made > 0 {
                    self.selected_row_idx = Some(pos - 1);
                    self.load_row_into_draft(pos - 1);
                    self.tab = WorkspaceTab::TreeTable;
                }
                self.recalc_cache();
                self.status_text = format!(
                    "按映射批量生成 {made} 行（跳过已存在来源 {skipped} 条，上限 200 行/次，状态：待核对）{}",
                    if map_errors.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "；{} 条未生成：{}",
                            map_errors.len(),
                            map_errors
                                .iter()
                                .take(3)
                                .cloned()
                                .collect::<Vec<_>>()
                                .join("；")
                        )
                    }
                );
            }
            AppMsg::EditMappingField(mi, field, val) => {
                if let Some(m) = self.doc.mappings.get_mut(mi) {
                    match field {
                        0 => m.item_name = val,
                        1 => m.formula_template = val,
                        2 => m.unit = val,
                        3 => m.layer_pattern = val,
                        4 => m.block_pattern = val,
                        _ => m.category = val,
                    }
                    self.is_dirty = true;
                    self.status_text = match validate_mapping(m) {
                        Ok(()) => format!(
                            "映射 [{}] 已更新（占位 {{LEN}}/{{AREA}}/{{COUNT}}/{{value}}）",
                            m.layer_pattern
                        ),
                        Err(e) => format!("映射校验：{e}"),
                    };
                }
            }
            AppMsg::EditCustomTemplateField(ti, field, val) => {
                if let Some(t) = self.doc.custom_templates.get_mut(ti) {
                    match field {
                        0 => t.name = val,
                        1 => {
                            t.formula_template = val;
                            t.sync_params_from_formula();
                        }
                        2 => t.unit = val,
                        3 => t.scope = val,
                        _ => t.version = val,
                    }
                    self.is_dirty = true;
                    self.status_text = match t.validate() {
                        Ok(()) => {
                            format!("自定义模板「{}」已更新，参数 {} 个", t.name, t.params.len())
                        }
                        Err(e) => format!("模板校验：{e}"),
                    };
                }
            }
            AppMsg::EditCustomTemplateParam(ti, pi, field, val) => {
                if let Some(prm) = self
                    .doc
                    .custom_templates
                    .get_mut(ti)
                    .and_then(|t| t.params.get_mut(pi))
                {
                    match field {
                        0 => prm.label = val,
                        1 => prm.default_value = val,
                        _ => prm.unit = val,
                    }
                    self.is_dirty = true;
                }
            }
            AppMsg::DeleteCustomTemplate(ti) => {
                if ti < self.doc.custom_templates.len() {
                    self.push_undo();
                    let removed = self.doc.custom_templates.remove(ti);
                    self.is_dirty = true;
                    self.status_text = format!("已删除自定义模板「{}」", removed.name);
                }
            }
            AppMsg::ColDragPressed(x) => {
                // beta.31 起始宽取当前显示宽（非 settings 原始值，
                // 公式列原始 180 显示钳 220 时不再有 40px 死区）；
                // 窄屏压缩时同样可拖（增量加到 settings 宽）。
                match self.col_boundary_at(x) {
                    Some((idx, display_w)) => {
                        self.col_drag = Some((idx, x, display_w));
                        self.col_hover = Some(idx);
                    }
                    None => {
                        self.col_drag = None;
                        self.col_hover = None;
                    }
                }
            }
            AppMsg::ColDragMoved(x, pressed) => {
                if pressed {
                    // 拖拽中实时更新列宽跟手（事件已在回调层合并）
                    self.apply_col_drag_to(x);
                } else if self.col_drag.is_some() {
                    // 未收到 Released 就变成未按下（捕获丢失/移出
                    // 窗口松手）：按当前坐标收尾并保存，旧版直接
                    // 丢弃 col_drag 不落盘，改宽重启即还原。
                    self.apply_col_drag_to(x);
                    if let Some((idx, _, _)) = self.col_drag.take() {
                        self.col_hover = Some(idx);
                        tray::save_settings(&self.settings);
                    }
                } else {
                    // 悬停：只更新列界高亮/光标状态
                    self.col_hover = self.col_boundary_at(x).map(|(idx, _)| idx);
                }
            }
            AppMsg::ColDragReleased(x) => {
                if self.col_drag.is_some() {
                    // 补齐合并丢弃的末段位移再保存
                    self.apply_col_drag_to(x);
                    if let Some((idx, _, _)) = self.col_drag.take() {
                        self.col_hover = Some(idx);
                    }
                    tray::save_settings(&self.settings);
                }
            }
            AppMsg::ColDragExited => {
                if self.col_drag.is_none() {
                    self.col_hover = None;
                }
            }
            AppMsg::ColDragCoalesced => {} // 事件合并丢弃，无状态变化
            AppMsg::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
            }
            AppMsg::ClearBlockExclusions => {
                self.cad_excluded_blocks.clear();
                self.refresh_cad_caches();
                self.status_text = "已清除全部图块排除，计数恢复为总数".into();
            }
            AppMsg::PickReimportCad => {
                if self.active_drawing_idx.is_none() {
                    self.status_text = "当前无图纸：请先导入图纸，重导差异针对当前图纸 id".into();
                } else {
                    context.spawn_background(|_| {
                        let picked = rfd::FileDialog::new()
                            .set_title("重新导入当前图纸（同 id 差异对比）")
                            .add_filter("图纸", &["dwg", "dxf", "pdf", "png", "jpg", "jpeg"])
                            .pick_file();
                        match picked {
                            Some(path) => AppMsg::CadReimportLoaded(load_cad_file(&path)),
                            None => AppMsg::CadReimportLoaded(Err("已取消重新导入".into())),
                        }
                    });
                }
            }
            AppMsg::CadReimportLoaded(Ok(new_cad)) => {
                let Some(idx) = self
                    .active_drawing_idx
                    .filter(|&i| i < self.doc.drawings.len())
                else {
                    self.update(AppMsg::CadLoaded(Ok(new_cad)), context);
                    return;
                };
                self.push_undo();
                // 重导后几何候选 bounds 已失效，须重新扫描
                self.geo_candidates.clear();
                self.geo_checked.clear();
                self.geo_scanned_for = None;
                self.geo_selected = None;
                let d_id = self.doc.drawings[idx].id.clone();
                // 按旧量测标签在新图纸重算，组装新量测集（无法重算的保留旧值）
                let mut unrecomputed = 0usize;
                let new_subset: Vec<MeasurementRecord> = self
                    .doc
                    .measurements
                    .iter()
                    .filter(|m| m.drawing_id == d_id)
                    .map(|m| {
                        let mut n = m.clone();
                        match self.recompute_measurement_on(&new_cad, m) {
                            Some(v) => n.raw_value = v,
                            None => unrecomputed += 1,
                        }
                        n
                    })
                    .collect();
                let mut full_new: Vec<MeasurementRecord> = self
                    .doc
                    .measurements
                    .iter()
                    .filter(|m| m.drawing_id != d_id)
                    .cloned()
                    .collect();
                full_new.extend(new_subset.iter().cloned());
                // 人工覆盖/锁定行受影响的量测保留旧值，不静默覆盖
                let diffs = apply_measurement_diff(&mut self.doc, &full_new);
                self.diff_held = new_subset
                    .iter()
                    .filter(|m| {
                        diffs
                            .iter()
                            .any(|d| d.measurement_id == m.id && !d.can_auto_apply())
                    })
                    .cloned()
                    .collect();
                let held_cnt = self.diff_held.len();
                let changed_cnt = diffs.len();
                self.diff_report = diffs;
                // 替换图纸 payload（保留楼层/专业/图号/版本等 meta）
                self.cad_mm_to_m = (new_cad.scale - 0.001).abs() < 1e-12;
                {
                    let slot = &mut self.doc.drawings[idx];
                    slot.name = new_cad.display_name.clone();
                    slot.source_sha256 = new_cad.source_sha256.clone();
                    slot.unit_mm_to_m = self.cad_mm_to_m;
                    if let Ok(json) = new_cad.to_json() {
                        slot.payload_json = json;
                    }
                }
                self.cad_doc = Some(new_cad);
                self.cad_highlight_layer = None;
                self.cad_focus_bounds = None;
                self.cad_selected_region = None;
                self.cad_measure_first = None;
                self.cad_pending = None;
                self.cad_excluded_blocks.clear();
                self.cad_zoom = 1.0;
                self.cad_pan_x = 0.0;
                self.cad_pan_y = 0.0;
                self.cad_invalidate_frame_view();
                self.refresh_cad_caches();
                self.rerender_cad_preview();
                self.recalc_cache();
                self.status_text = format!(
                    "重导 [{d_id}] 完成：{changed_cnt} 条量测变化（右侧/汇总页看旧/新/差额），{held_cnt} 条因人工覆盖/锁定保留旧值待确认，{unrecomputed} 条未能自动重算保留旧值{}",
                    // 同图重导沿用原分幅范围；新版图纸坐标若移位须复核/重新分幅
                    if self.sheet_scopes.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "；原 {} 幅分幅沿用旧范围，请复核青框位置，移位时重新自动分幅",
                            self.sheet_scopes.len()
                        )
                    }
                );
            }
            AppMsg::CadReimportLoaded(Err(e)) => {
                if e.contains("扫描") {
                    // 重导的是扫描 PDF：当前图纸不被替换，挂手动量测入口
                    self.update(
                        AppMsg::CadScanPdfDetected("扫描PDF（重导）".into(), e),
                        context,
                    );
                } else {
                    self.status_text = e;
                }
            }
            AppMsg::ExportDiffReport => {
                if self.diff_report.is_empty() {
                    self.status_text =
                        "当前无重导差异报告：先「重新导入(差异对比)」生成差异后再导出".into();
                } else {
                    let diffs = self.diff_report.clone();
                    context.spawn_background(move |_| {
                        let picked = rfd::FileDialog::new()
                            .set_title("导出图纸版本差异报告")
                            .add_filter("Excel", &["xlsx"])
                            .set_file_name("图纸版本差异报告.xlsx")
                            .save_file();
                        match picked {
                            Some(path) => match gcsp_export::export_diff_report_xlsx(&diffs, &path)
                            {
                                Ok(()) => AppMsg::XlsxExported(Ok(path)),
                                Err(e) => {
                                    AppMsg::XlsxExported(Err(format!("差异报告导出失败: {e}")))
                                }
                            },
                            None => AppMsg::XlsxExported(Err("已取消导出差异报告".into())),
                        }
                    });
                }
            }
            AppMsg::ApplyHeldDiff => {
                if self.diff_held.is_empty() {
                    self.status_text = "无待确认的重导量测".into();
                } else {
                    self.push_undo();
                    let held = std::mem::take(&mut self.diff_held);
                    let cnt = held.len();
                    for h in held {
                        if let Some(m) = self.doc.measurements.iter_mut().find(|m| m.id == h.id) {
                            *m = h;
                        } else {
                            self.doc.measurements.push(h);
                        }
                    }
                    self.diff_report.clear();
                    self.recalc_cache();
                    self.status_text = format!(
                        "已人工确认并应用 {cnt} 条重导量测新值（人工覆盖行公式不变，量测值更新）"
                    );
                }
            }
            AppMsg::DismissDiffReport => {
                self.diff_report.clear();
                self.diff_held.clear();
                self.status_text = "已关闭重导差异报告（保留旧量测值，未应用待确认新值）".into();
            }
        }
        // 页签跟随：指认打开→图层；新识别结果→识别结果；新重导差异→
        // 待处理；画布拾取新选中/新待确认量测→选中。用户手动切页签
        // （SetCadSideTab）时上述均无变化，不会被覆盖。
        if self.show_layer_assign && !prev_assign {
            self.cad_side_tab = CadSideTab::Layers;
        } else if (self.geo_scanned_for.is_some() && self.geo_scanned_for != prev_geo)
            || (self.rebar_scanned_for.is_some() && self.rebar_scanned_for != prev_rebar)
        {
            self.cad_side_tab = CadSideTab::Results;
        } else if !self.diff_report.is_empty() && !prev_diff {
            self.cad_side_tab = CadSideTab::Pending;
        } else if (!prev_pending && self.cad_pending.is_some())
            || (is_canvas_pick
                && self.cad_selected_region.is_some()
                && self.cad_selected_region != prev_sel)
        {
            self.cad_side_tab = CadSideTab::Selected;
        }
        // beta.30 B7 完成性动作后清选步覆盖，回到推断当前步
        if self.geo_scanned_for != prev_geo || self.rebar_scanned_for != prev_rebar {
            self.cad_step_override = None;
        }
        // beta.30 B1/B2：切页签（主/右栏，含程序化跟随）自动关弹窗
        if self.tab != prev_tab || self.cad_side_tab != prev_side {
            self.show_settings = false;
            self.show_mapping = false;
        }
        // beta.30 B5：分幅类别缓存（长度变化时重算，view 不扫全图）
        if self.sheet_kinds_cache.len() != self.sheet_scopes.len() {
            self.sheet_kinds_cache = match &self.cad_doc {
                Some(cad) => self
                    .sheet_scopes
                    .iter()
                    .map(|sc| classify_sheet_kind(cad, sc).0)
                    .collect(),
                None => vec![SheetKind::Unknown; self.sheet_scopes.len()],
            };
        }
        // v1.2.0: 每次消息处理后，若工程已修改则自动保存草稿（内容哈希去重）
        if !skip_autosave {
            self.write_autosave_draft();
        }
    }

    fn view(&self, _input: &(), context: &mut ViewContext<Self>) -> View {
        // 小屏派生布局（1366x768@125% 约 1093 DIP 宽）：narrow 时自动
        // 折叠常量区/公式模板区、压缩列宽、缩短工具栏文案、收缩画布；
        // 全部为 effective 值，用户 settings 不改写，拉宽自动恢复。
        let narrow = self.is_narrow();
        let eff_show_constants = self.tab != WorkspaceTab::Cad; // beta.10 常量区常驻可见（兔兔式），不再展开才见
        let eff_show_wizard = self.eff_show_wizard();
        let (eff_canvas_w, eff_canvas_h) = self.eff_canvas_size();
        tray::set_effective_wizard_visible(false);
        // 发布滚轮画布区域（近似左缘=边距8+左侧栏+分隔8+内衬6），供子类化判断光标是否在画布列
        // beta.19：只发布激活与尺寸，画布左上角由指针事件动态记录
        tray::set_wheel_canvas(
            self.tab == WorkspaceTab::Cad && self.cad_doc.is_some(),
            eff_canvas_w,
            eff_canvas_h,
        );
        let pal = ThemePalette::for_mode(self.settings.is_dark);
        // 主题色同步（修深色切换整屏变暗文字不可见）：同一帧把窗口
        // RequestedTheme + 标题栏主题切到与调色板一致，原生控件
        // （TextBox/ComboBox/滚动条/Button 状态色）随之切换，
        // 不再出现深色背景配浅色主题文字的中间态。
        context.window_visuals(WindowVisuals::new().theme(if self.settings.is_dark {
            WindowTheme::Dark
        } else {
            WindowTheme::Light
        }));
        let fg_pri = Brush::Solid(pal.text_pri);
        let fg_mut = Brush::Solid(pal.text_mut);
        let fg_acc = Brush::Solid(pal.text_acc);
        let evals = &self.cached_evals;
        let d = self.doc.total_decimals;
        // 旧设置文件里可能存了低于下限的行高，渲染时再钳制一次防压缩重叠
        let row_h = self.settings.row_height.clamp(MIN_ROW_H, MAX_ROW_H);
        let show_source_col = self.eff_show_source_col();
        // beta.36 十列像素宽单一口径（公式剩余宽/隐藏列 0/滚动条
        // 预留），beta.7 扩十一列，与列界命中、高亮竖线、单元格
        // 覆盖层共用 eff_table_widths
        let table_widths = self.eff_table_widths();
        let cols = dynamic_table_cols(&table_widths);
        // v1.2.1 表头/行容器显式总宽锁定：表头无滚动条、比行区宽
        // 一个滚动条预留，Grid 会把多余宽分摊进像素列，表头列界
        // 逐列右移与行错位（v1.2.0 实测）。显式总宽+左对齐后
        // 多余宽只留表格右侧，十一列界表头/行严格垂直对齐。
        let table_total_w = table_total_width(&table_widths);
        debug_assert!((table_col_boundaries(&table_widths)[10] - table_total_w).abs() < 1e-9);
        let handle_col = |id: u8| {
            if self.active_drag_edge == id {
                pal.sel_bar
            } else {
                pal.border
            }
        };

        // 1.3.0 顶栏：左工程名，中分段页签（计算书/图纸算量/
        // 汇总导出），右撤销/重做/新建/打开/保存/导出/模板/设置。
        // 每页一个蓝色主按钮：计算书=+明细，汇总=导出 Excel，
        // 图纸=自动算量（画布区）；其余次/工具按钮无边框。
        let tab_btn = |label: &'static str, tab: WorkspaceTab, context: &mut ViewContext<Self>| {
            let active = self.tab == tab;
            Button::new()
                .resource_overrides(if active {
                    btn_feedback_sel(&pal)
                } else {
                    btn_feedback(&pal)
                })
                .background(Brush::Solid(if active {
                    pal.sel_bg
                } else {
                    Color::transparent()
                }))
                .content(if active {
                    btn_txt_bold(label, pal.sel_text)
                } else {
                    btn_txt(label, pal.text_pri)
                })
                .on_click(context.message(AppMsg::SwitchTab(tab)))
        };
        let top_bar = round_card(
            pal.toolbar_bg,
            pal.border,
            Thickness::new(10.0, 6.0, 10.0, 6.0),
            8.0,
            Grid::new()
                .columns([
                    GridLength::Pixel(if self.sidebar_collapsed { 270.0 } else { 206.0 }),
                    GridLength::Star(1.0),
                    GridLength::Auto,
                ])
                .column_spacing(10.0)
                .children((
                    Button::new()
                        .resource_overrides(if self.sidebar_collapsed {
                            btn_feedback_sel(&pal)
                        } else {
                            btn_feedback(&pal)
                        })
                        .background(Brush::Solid(if self.sidebar_collapsed {
                            pal.sel_bg
                        } else {
                            pal.btn_bg
                        }))
                        .horizontal_alignment(HorizontalAlignment::Left)
                        .content(btn_txt(
                            if self.sidebar_collapsed { "☰ 展开侧栏" } else { "☰" },
                            if self.sidebar_collapsed { pal.sel_text } else { pal.text_pri },
                        ))
                        .on_click(context.message(AppMsg::ToggleSidebar))
                        .grid_column(0),
                    TextBlock::new()
                        .margin(Thickness::new(
                            if self.sidebar_collapsed { 108.0 } else { 44.0 },
                            0.0,
                            0.0,
                            0.0,
                        ))
                        .text(if self.doc.project_name.trim().is_empty() {
                            "未命名工程".to_string()
                        } else {
                            self.doc.project_name.clone()
                        })
                        .foreground(fg_pri.clone())
                        .font_size(13.5)
                        .text_wrapping(TextWrapping::NoWrap)
                        .text_trimming(TextTrimming::CharacterEllipsis)
                        .max_lines(1)
                        .vertical_alignment(VerticalAlignment::Center)
                        .grid_column(0),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(2.0)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .grid_column(1)
                        .children((
                            tab_btn("计算书", WorkspaceTab::TreeTable, context),
                            tab_btn("图纸算量", WorkspaceTab::Cad, context),
                            tab_btn("汇总导出", WorkspaceTab::Summary, context),
                        )),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(4.0)
                        .grid_column(2)
                        .children((
                            Button::new()
                                .resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(Color::transparent()))
                                .content(btn_txt(
                                    &format!(
                                        "↶{}",
                                        if narrow {
                                            String::new()
                                        } else {
                                            format!("撤销({})", self.undo_stack.len())
                                        }
                                    ),
                                    pal.text_pri,
                                ))
                                .on_click(context.message(AppMsg::Undo)),
                            Button::new()
                                .resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(Color::transparent()))
                                .content(btn_txt(
                                    &format!(
                                        "↷{}",
                                        if narrow {
                                            String::new()
                                        } else {
                                            format!("重做({})", self.redo_stack.len())
                                        }
                                    ),
                                    pal.text_pri,
                                ))
                                .on_click(context.message(AppMsg::Redo)),
                            Button::new()
                                .resource_overrides(if self.show_new_menu {
                                    btn_feedback_sel(&pal)
                                } else {
                                    btn_feedback(&pal)
                                })
                                .background(Brush::Solid(if self.show_new_menu {
                                    pal.sel_bg
                                } else {
                                    pal.btn_bg
                                }))
                                .content(btn_txt(
                                    "新建 ▾",
                                    if self.show_new_menu {
                                        pal.sel_text
                                    } else {
                                        pal.text_pri
                                    },
                                ))
                                .on_click(context.message(AppMsg::ToggleNewMenu)),
                            Button::new()
                                .resource_overrides(if self.show_open_menu {
                                    btn_feedback_sel(&pal)
                                } else {
                                    btn_feedback(&pal)
                                })
                                .background(Brush::Solid(if self.show_open_menu {
                                    pal.sel_bg
                                } else {
                                    pal.btn_bg
                                }))
                                .content(btn_txt(
                                    "打开 ▾",
                                    if self.show_open_menu {
                                        pal.sel_text
                                    } else {
                                        pal.text_pri
                                    },
                                ))
                                .on_click(context.message(AppMsg::ToggleOpenMenu)),
                            Button::new()
                                .resource_overrides(if self.is_dirty {
                                    btn_feedback_save_dirty(&pal)
                                } else {
                                    btn_feedback_plain(&pal)
                                })
                                .background(Brush::Solid(if self.is_dirty {
                                    pal.sel_bg
                                } else {
                                    pal.btn_bg
                                }))
                                .content(if self.is_dirty {
                                    <StackPanel as Into<View>>::into(
                                        StackPanel::new()
                                            .orientation(Orientation::Horizontal)
                                            .spacing(5.0)
                                            .vertical_alignment(VerticalAlignment::Center)
                                            .children((
                                                Border::new()
                                                    .background(Brush::Solid(pal.sel_text))
                                                    .width(7.0)
                                                    .height(7.0)
                                                    .corner_radius(CornerRadius::uniform(3.5))
                                                    .vertical_alignment(VerticalAlignment::Center),
                                                btn_txt_bold("保存", pal.sel_text),
                                            )),
                                    )
                                } else {
                                    <TextBlock as Into<View>>::into(btn_txt("保存", pal.text_pri))
                                })
                                .on_click(context.message(AppMsg::SaveProject)),
                            Button::new()
                                .resource_overrides(if self.tab == WorkspaceTab::Summary {
                                    btn_feedback_cta(&pal)
                                } else {
                                    btn_feedback(&pal)
                                })
                                .background(Brush::Solid(if self.tab == WorkspaceTab::Summary {
                                    pal.cta_bg
                                } else {
                                    pal.btn_bg
                                }))
                                .content(btn_txt_bold(
                                    if narrow { "导出" } else { "导出 Excel" },
                                    if self.tab == WorkspaceTab::Summary {
                                        pal.cta_text
                                    } else {
                                        pal.text_pri
                                    },
                                ))
                                .on_click(context.message(AppMsg::PickExportXlsx(false))),
                            if self.tab == WorkspaceTab::Cad {
                                <Grid as Into<View>>::into(Grid::new())
                            } else {
                                Button::new()
                                    .resource_overrides(if self.show_wizard_drawer {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if self.show_wizard_drawer {
                                        pal.sel_bg
                                    } else {
                                        Color::transparent()
                                    }))
                                    .content(btn_txt(
                                        "公式模板",
                                        if self.show_wizard_drawer {
                                            pal.sel_text
                                        } else {
                                            pal.text_pri
                                        },
                                    ))
                                    .on_click(context.message(AppMsg::ToggleWizardPanel))
                                    .into()
                            },
                            Button::new()
                                .resource_overrides(if self.show_settings {
                                    btn_feedback_sel(&pal)
                                } else {
                                    btn_feedback(&pal)
                                })
                                .background(Brush::Solid(if self.show_settings {
                                    pal.sel_bg
                                } else {
                                    Color::transparent()
                                }))
                                .content(btn_txt(
                                    if narrow { "⚙" } else { "⚙ 设置" },
                                    if self.show_settings {
                                        pal.sel_text
                                    } else {
                                        pal.text_pri
                                    },
                                ))
                                .on_click(context.message(AppMsg::ToggleSettingsPanel)),
                        )),
                )),
        )
        .grid_row(0);

        // 面板展开固定行高：设置/新建/确认条所在行给固定 Pixel 高，
        // 展开时高度恒定不随内容压缩下方表格（表格行 Star 只在展开/
        // 收起瞬间变化一次）；收起为 0 不留空白占位（取舍：不常驻
        // 预留 96px）。sub_h 优先级与 sub_bar 内容优先级一致，
        // 内容超出固定高时裁剪（height=min=max 锁定）。
        let sub_h = self.sub_bar_height();
        let sub_bar: Grid = if self.pending_unsaved.is_some() {
            // v1.2.0: 未保存拦截确认条
            round_card(
                pal.grp1_bg, pal.warn, Thickness::new(12.0, 6.0, 12.0, 6.0), 8.0,
                Grid::new().columns([GridLength::Star(1.0), GridLength::Auto, GridLength::Auto]).column_spacing(8.0).children((
                    TextBlock::new().text("⚠ 当前工程有未保存修改，草稿已自动保存。继续将放弃未保存内容（可从草稿文件恢复），确定吗？").text_wrapping(TextWrapping::Wrap).foreground(Brush::Solid(pal.warn)).font_size(12.5).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                    Button::new().resource_overrides(btn_feedback_danger(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(10.0, 5.0, 10.0, 5.0)).content(btn_txt("放弃未保存并继续", pal.text_pri)).on_click(context.message(AppMsg::ConfirmDiscardPending)).grid_column(1),
                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(10.0, 5.0, 10.0, 5.0)).content(btn_txt("取消", pal.text_pri)).on_click(context.message(AppMsg::CancelDiscardPending)).grid_column(2),
                )),
            )
        } else if self.show_new_proj_bar {
            let sel_cnt = self.new_proj_divs.iter().filter(|&&b| b).count();
            let div_btns: Vec<View> = DIVISION_OPTIONS.iter().enumerate().map(|(i, (label, _))| {
                let checked = self.new_proj_divs[i];
                Button::new().resource_overrides(if checked { btn_feedback_sel(&pal) } else { if checked { btn_feedback_sel(&pal) } else { btn_feedback(&pal) } }).background(Brush::Solid(if checked { pal.sel_bg } else { pal.btn_bg }))
                    .content(btn_txt(&check_label(checked, label), if checked { pal.sel_text } else { pal.text_pri }))
                    .on_click(context.message(AppMsg::ToggleNewDiv(i))).into()
            }).collect();
            round_card(
                pal.grp1_bg, pal.border, Thickness::new(12.0, 8.0, 12.0, 8.0), 8.0,
                StackPanel::new().spacing(6.0).children((
                    Grid::new().columns([GridLength::Auto, GridLength::Pixel(230.0), GridLength::Auto, GridLength::Star(1.0), GridLength::Auto, GridLength::Auto]).column_spacing(8.0).children((
                        TextBlock::new().text("自定义工程名称:").foreground(fg_acc.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                        themed_text_box(&pal).placeholder_text("如：XX住宅楼工程算量").text(self.new_proj_name.as_str()).on_text_changed(context.callback(msg_new_proj_name)).grid_column(1),
                        TextBlock::new().text("快捷预设:").foreground(fg_mut.clone()).vertical_alignment(VerticalAlignment::Center).grid_column(2),
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).grid_column(3).children((
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("空白", pal.text_pri)).on_click(context.message(AppMsg::ApplyNewPreset([false; 9]))),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("全选综合", pal.text_pri)).on_click(context.message(AppMsg::ApplyNewPreset([true; 9]))),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("土建", pal.text_pri)).on_click(context.message(AppMsg::ApplyNewPreset([true, true, true, false, false, false, false, false, false]))),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("水电", pal.text_pri)).on_click(context.message(AppMsg::ApplyNewPreset([false, false, false, true, true, true, false, false, false]))),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("装修", pal.text_pri)).on_click(context.message(AppMsg::ApplyNewPreset([false, false, false, false, false, false, true, true, false]))),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("钢筋", pal.text_pri)).on_click(context.message(AppMsg::ApplyNewPreset([false, false, false, false, false, false, false, false, true]))),
                        )),
                        Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt(&format!("确认创建({sel_cnt}分部)"), pal.sel_text)).on_click(context.message(AppMsg::ConfirmCreateProject)).grid_column(4),
                        Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("取消", pal.text_pri)).on_click(context.message(AppMsg::ToggleNewProjBar)).grid_column(5),
                    )),
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children(div_btns),
                )),
            )
        } else { Grid::new() }.height(sub_h).min_height(sub_h).max_height(sub_h).grid_row(1);

        // 2. 左侧栏 beta.34：计算书只显示到分部一级（level0），
        // 图纸页换图幅列表（楼栋/楼层/层高/是否已生成，可收起）
        let mut tree_nav_btns: Vec<View> = Vec::new();
        if self.tab == WorkspaceTab::Cad {
            tree_nav_btns.push(
                instant_select_row(
                    if self.active_scope.is_none() {
                        pal.row_sel
                    } else {
                        pal.surface_bg
                    },
                    self.active_scope.is_none(),
                    pal.sel_bar,
                    pal.grid_line,
                    28.0,
                    Grid::new().children((TextBlock::new()
                        .text("整图（未选图幅）")
                        .foreground(fg_acc.clone())
                        .font_size(12.0)
                        .vertical_alignment(VerticalAlignment::Center)
                        .margin(Thickness::new(10.0, 0.0, 6.0, 0.0)),)),
                    context.message(AppMsg::SelectSheetScope(None)),
                )
                .into(),
            );
            if self.sheet_scopes.is_empty() {
                tree_nav_btns.push(
                    TextBlock::new()
                        .text(
                            "尚未分幅：导入图纸后点①自动分幅，这里列各图幅楼栋/楼层/层高/生成状态",
                        )
                        .foreground(fg_mut.clone())
                        .font_size(11.5)
                        .text_wrapping(TextWrapping::Wrap)
                        .margin(Thickness::new(10.0, 8.0, 8.0, 0.0))
                        .into(),
                );
            }
            for (i, sc) in self.sheet_scopes.iter().enumerate() {
                if !self.cad_search.trim().is_empty()
                    && !format!("{} {} {}", sc.name, sc.floor, self.scope_building(i))
                        .to_lowercase()
                        .contains(&self.cad_search.trim().to_lowercase())
                {
                    continue;
                }
                let active = self.active_scope == Some(i);
                let kind = self
                    .sheet_kinds_cache
                    .get(i)
                    .copied()
                    .unwrap_or(SheetKind::Unknown);
                let building = self.scope_building(i);
                let floor = self.scope_floor_label(i);
                let generated = self.scope_generated(i);
                // 图幅卡：名称/楼层层高两行 + 右侧待算/已算小标签
                // （状态不再挤在第二行尾被截断）
                let label = format!(
                    "{}\n{}{}{} · 层高{}",
                    sc.name,
                    if building.is_empty() {
                        String::new()
                    } else {
                        format!("{building} ")
                    },
                    if floor.is_empty() {
                        "楼层未填".to_string()
                    } else {
                        floor
                    },
                    match kind {
                        SheetKind::Plan => "",
                        SheetKind::Excluded => "（排除）",
                        SheetKind::Unknown => "（未知）",
                    },
                    sc.storey_height_m
                        .map(|h| format!("{h}m"))
                        .unwrap_or_else(|| "未填".into()),
                );
                tree_nav_btns.push(
                    instant_select_row(
                        if active { pal.row_sel } else { pal.surface_bg },
                        active,
                        pal.sel_bar,
                        pal.grid_line,
                        44.0,
                        Grid::new()
                            .columns([GridLength::Star(1.0), GridLength::Auto])
                            .column_spacing(6.0)
                            .children((
                                TextBlock::new()
                                    .text(label)
                                    .foreground(fg_pri.clone())
                                    .font_size(11.5)
                                    .text_wrapping(TextWrapping::NoWrap)
                                    .text_trimming(TextTrimming::CharacterEllipsis)
                                    .max_lines(2)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .margin(Thickness::new(8.0, 0.0, 0.0, 0.0))
                                    .grid_column(0),
                                Border::new()
                                    .background(Brush::Solid(if generated {
                                        pal.sel_bg
                                    } else {
                                        pal.amber_bg
                                    }))
                                    .border_brush(Brush::Solid(if generated {
                                        pal.sel_border
                                    } else {
                                        pal.amber_border
                                    }))
                                    .border_thickness(Thickness::uniform(1.0))
                                    .corner_radius(CornerRadius::uniform(8.0))
                                    .padding(Thickness::new(7.0, 2.0, 7.0, 2.0))
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .margin(Thickness::new(0.0, 0.0, 8.0, 0.0))
                                    .grid_column(1)
                                    .content(
                                        TextBlock::new()
                                            .text(if generated { "已算" } else { "待算" })
                                            .foreground(Brush::Solid(if generated {
                                                pal.sel_text
                                            } else {
                                                pal.amber_text
                                            }))
                                            .font_size(11.0),
                                    ),
                            )),
                        context.message(AppMsg::SelectSheetScope(Some(i))),
                    )
                    .into(),
                );
            }
        } else {
            for (di, drw) in self.doc.drawings.iter().enumerate() {
                let active = self.active_drawing_idx == Some(di);
                tree_nav_btns.push(
                    instant_select_row(
                        if active {
                            pal.btn_active_bg
                        } else {
                            pal.surface_bg
                        },
                        active,
                        pal.sel_bar,
                        pal.grid_line,
                        26.0,
                        Grid::new().children((TextBlock::new()
                            .text(format!("图 [{}] {}", drw.id, drw.meta_label()))
                            .foreground(fg_acc.clone())
                            .font_size(11.5)
                            .vertical_alignment(VerticalAlignment::Center)
                            .margin(Thickness::new(8.0, 0.0, 4.0, 0.0)),)),
                        context.message(AppMsg::SelectSavedDrawing(di)),
                    )
                    .into(),
                );
            }
            // beta.9 左树：项目根 > 文件夹(可嵌套) > 计算表 >
            // 分部（当前表）。顶部小工具栏/底部操作条在 sidebar
            // 组装处（tree_toolbar/tree_bottom），树内只放节点行，
            // 无一排挤裁切按钮、无独立重命名输入框。
            // 原地重命名行预建（至多一行，Enter/✓确认 Esc/✕取消；
            // TextBox 无按键事件，Border on_key_up 收冒泡按键，
            // 同 calc_view Esc 先例，真机未验证）
            let mut rename_view: Option<View> = self.tree_rename.as_ref().map(|(_, _, draft)| {
                let sender = context.sender();
                Border::new()
                    .background(Brush::Solid(pal.row_sel))
                    .on_key_up(RoutedCallback::new(move |info: KeyEventInfo| {
                        if info.key == VirtualKey::ENTER {
                            let _ = sender.send(AppMsg::CommitTreeRename);
                            true
                        } else if info.key == VirtualKey::ESCAPE {
                            let _ = sender.send(AppMsg::CancelTreeRename);
                            true
                        } else {
                            false
                        }
                    }))
                    .content(
                        Grid::new()
                            .columns([
                                GridLength::Star(1.0),
                                GridLength::Pixel(30.0),
                                GridLength::Pixel(30.0),
                            ])
                            .column_spacing(3.0)
                            .margin(Thickness::new(24.0, 2.0, 4.0, 2.0))
                            .children((
                                themed_text_box(&pal)
                                    .text(draft.as_str())
                                    .on_text_changed(context.callback(|t: Rc<str>| {
                                        AppMsg::EditTreeRenameDraft(t.to_string())
                                    }))
                                    .grid_column(0),
                                Button::new()
                                    .resource_overrides(btn_feedback_sel(&pal))
                                    .background(Brush::Solid(pal.sel_bg))
                                    .padding(Thickness::uniform(0.0))
                                    .content(btn_txt_small("✓", pal.sel_text))
                                    .on_click(context.message(AppMsg::CommitTreeRename))
                                    .grid_column(1),
                                Button::new()
                                    .resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .padding(Thickness::uniform(0.0))
                                    .content(btn_txt_small("✕", pal.text_pri))
                                    .on_click(context.message(AppMsg::CancelTreeRename))
                                    .grid_column(2),
                            )),
                    )
                    .into()
            });
            let root_expanded = !self.tree_collapsed.contains("root");
            let root_label = if self.doc.project_name.trim().is_empty() {
                "全部工程总表".to_string()
            } else {
                format!("{}（全部总表）", self.doc.project_name.trim())
            };
            tree_nav_btns.push(tree_node_row(
                &pal,
                2.0,
                self.show_all_sheets && self.selected_folder_id.is_none(),
                Some((
                    root_expanded,
                    context.message(AppMsg::ToggleTreeNode("root".to_string())),
                )),
                format!("🏠 {root_label}"),
                true,
                context.message(AppMsg::SelectCalcSheet(None)),
            ));
            if root_expanded {
                // DFS：同级先文件夹后计算表（Vec 序即同级序）；
                // 栈元素 (是否文件夹, id, 深度)，逆序入栈保序
                let mut stack: Vec<(bool, String, usize)> = Vec::new();
                for sh in self.doc.sheets_in_folder("").iter().rev() {
                    stack.push((false, sh.id.clone(), 1));
                }
                for f in self.doc.child_folders("").iter().rev() {
                    stack.push((true, f.id.clone(), 1));
                }
                while let Some((is_folder, id, depth)) = stack.pop() {
                    let indent = 2.0 + depth as f64 * 16.0;
                    let renaming = self
                        .tree_rename
                        .as_ref()
                        .is_some_and(|(f, rid, _)| *f == is_folder && *rid == id);
                    if is_folder {
                        let name = self.doc.folder_name(&id).to_string();
                        let key = format!("folder:{id}");
                        let expanded = !self.tree_collapsed.contains(&key);
                        let has_kids = !self.doc.child_folders(&id).is_empty()
                            || !self.doc.sheets_in_folder(&id).is_empty();
                        if renaming {
                            if let Some(v) = rename_view.take() {
                                tree_nav_btns.push(v);
                            }
                        } else {
                            tree_nav_btns.push(tree_node_row(
                                &pal,
                                indent,
                                self.selected_folder_id.as_deref() == Some(id.as_str()),
                                if has_kids {
                                    Some((expanded, context.message(AppMsg::ToggleTreeNode(key))))
                                } else {
                                    None
                                },
                                format!("📁 {name}"),
                                true,
                                context.message(AppMsg::SelectCalcFolder(id.clone())),
                            ));
                        }
                        if expanded {
                            for sh in self.doc.sheets_in_folder(&id).iter().rev() {
                                stack.push((false, sh.id.clone(), depth + 1));
                            }
                            for f in self.doc.child_folders(&id).iter().rev() {
                                stack.push((true, f.id.clone(), depth + 1));
                            }
                        }
                    } else {
                        let name = self.doc.sheet_name(&id).to_string();
                        let cnt = self.doc.sheet_item_count(&id);
                        let is_cur = !self.show_all_sheets && id == self.doc.active_sheet_id;
                        let key = format!("sheet:{id}");
                        let expanded = !self.tree_collapsed.contains(&key);
                        if renaming {
                            if let Some(v) = rename_view.take() {
                                tree_nav_btns.push(v);
                            }
                        } else {
                            tree_nav_btns.push(tree_node_row(
                                &pal,
                                indent,
                                is_cur && self.selected_folder_id.is_none(),
                                if is_cur {
                                    Some((expanded, context.message(AppMsg::ToggleTreeNode(key))))
                                } else {
                                    None
                                },
                                format!("📋 {name}（{cnt}项）"),
                                is_cur,
                                context.message(AppMsg::SelectCalcSheet(Some(id.clone()))),
                            ));
                        }
                        // 当前表分部目录（只到分部一级）
                        if is_cur && expanded {
                            let div_indent = indent + 16.0;
                            for (idx, (row, ev)) in
                                self.doc.rows.iter().zip(evals.iter()).enumerate()
                            {
                                if row.kind != RowKind::Group || row.level != 0 {
                                    continue;
                                }
                                if self.doc.effective_sheet_id(row) != self.doc.active_sheet_id {
                                    continue;
                                }
                                let is_sel = self.focus_group_idx == Some(idx);
                                tree_nav_btns.push(tree_node_row(
                                    &pal,
                                    div_indent,
                                    is_sel,
                                    None,
                                    format!(
                                        "§ {} {}",
                                        ev.tree_code,
                                        row.name.split('#').next().unwrap_or(&row.name)
                                    ),
                                    false,
                                    context.message(AppMsg::FocusTreeBranch(Some(idx))),
                                ));
                            }
                        }
                    }
                }
            }
        }

        let mut const_views: Vec<View> = vec![
            Grid::new()
                .columns([
                    GridLength::Pixel(54.0),
                    GridLength::Star(1.0),
                    GridLength::Auto,
                ])
                .margin(Thickness::new(8.0, 2.0, 8.0, 2.0))
                .children((
                    TextBlock::new()
                        .text("常量代码")
                        .foreground(fg_mut.clone())
                        .font_size(11.5)
                        .grid_column(0),
                    TextBlock::new()
                        .text("值")
                        .foreground(fg_mut.clone())
                        .font_size(11.5)
                        .grid_column(1),
                    TextBlock::new()
                        .text("单位")
                        .foreground(fg_mut.clone())
                        .font_size(11.5)
                        .grid_column(2),
                ))
                .into(),
        ];
        const_views.extend(
            builtin_constants()
                .into_iter()
                .map(|(sym, val, unit)| {
                    instant_select_row(
                        pal.surface_bg,
                        false,
                        pal.sel_bar,
                        pal.grid_line,
                        25.0,
                        Grid::new()
                            .columns([
                                GridLength::Pixel(54.0),
                                GridLength::Star(1.0),
                                GridLength::Auto,
                            ])
                            .margin(Thickness::new(8.0, 0.0, 8.0, 0.0))
                            .children((
                                TextBlock::new()
                                    .text(format!("@{sym}"))
                                    .foreground(fg_acc.clone())
                                    .font_size(12.0)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(0),
                                TextBlock::new()
                                    .text(format!("{val:.3}"))
                                    .foreground(fg_pri.clone())
                                    .font_size(12.0)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(1),
                                TextBlock::new()
                                    .text(unit)
                                    .foreground(fg_mut.clone())
                                    .font_size(11.0)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(2),
                            )),
                        context.message(AppMsg::AppendFormulaToken(sym)),
                    )
                    .into()
                })
                .collect::<Vec<View>>(),
        );
        // beta.9 常量区合并：内置 Φ 常量 + 用户常量（工程参数）
        // 同列左栏底部；点用户常量选中（底部删除作用于它），
        // 名称即公式变量名。新建/删除/导出在常量卡操作行。
        if !self.doc.parameters.is_empty() {
            const_views.push(
                TextBlock::new()
                    .text("用户常量（工程参数，点选后可删除）：")
                    .foreground(fg_mut.clone())
                    .font_size(11.0)
                    .margin(Thickness::new(8.0, 4.0, 8.0, 2.0))
                    .into(),
            );
            for (i, param) in self.doc.parameters.iter().enumerate() {
                let is_sel = self.selected_const_idx == Some(i);
                const_views.push(
                    instant_select_row(
                        if is_sel { pal.row_sel } else { pal.surface_bg },
                        is_sel,
                        pal.sel_bar,
                        pal.grid_line,
                        25.0,
                        Grid::new()
                            .columns([GridLength::Star(1.0), GridLength::Auto, GridLength::Auto])
                            .column_spacing(6.0)
                            .margin(Thickness::new(8.0, 0.0, 8.0, 0.0))
                            .children((
                                TextBlock::new()
                                    .text(param.name.as_str())
                                    .foreground(fg_acc.clone())
                                    .font_size(12.0)
                                    .text_wrapping(TextWrapping::NoWrap)
                                    .text_trimming(TextTrimming::CharacterEllipsis)
                                    .max_lines(1)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(0),
                                TextBlock::new()
                                    .text(format!("{}", param.value))
                                    .foreground(fg_pri.clone())
                                    .font_size(12.0)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(1),
                                TextBlock::new()
                                    .text(param.unit.as_str())
                                    .foreground(fg_mut.clone())
                                    .font_size(11.0)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(2),
                            )),
                        context.message(AppMsg::SelectConst(Some(i))),
                    )
                    .into(),
                );
            }
        }

        let (top_tree_ratio, bot_const_ratio) = if eff_show_constants {
            let t = self.settings.left_tree_pct.clamp(22.0, 82.0);
            (t, (100.0 - t).max(18.0))
        } else {
            (96.0, 4.0)
        }; // v1.2.0: 常量区折叠后把空间让给目录树
        // beta.9 左栏顶部小工具栏 + 底部操作条（业内参考图）：
        // 左栏宽 clamp 216..360、卡片内衬 8*2，内宽最窄 200。
        // 工具栏 Star/Star/30/30：两长钮各 (200-12-60)/2=64，
        // 「新建文件夹/新建计算表」5字*11.5+内衬8=65.5 略超，
        // 故小字内衬横 2：57.5+4=61.5<64 不裁切（默认宽 225
        // 内宽 209、长钮 68.5 更宽裕）。底部四钮行每钮
        // (200-12)/4=47，「重命名」3字 38.5 不裁；导出行两钮
        // 各 98，「导出当前表」65.5 不裁。任何按钮不超左栏。
        let small_btn = |context: &mut ViewContext<GcspApp>, label: &str, msg: AppMsg| -> Button {
            Button::new()
                .resource_overrides(btn_feedback(&pal))
                .background(Brush::Solid(pal.btn_bg))
                .padding(Thickness::new(2.0, 3.0, 2.0, 3.0))
                .content(btn_txt_small(label, pal.text_pri))
                .on_click(context.message(msg))
        };
        // 1.3.0第2批 左栏只留目录树和「＋/⋯」：新建/重命名/
        // 复制/移动/删除/导出全进⋯浮层菜单（menu_overlay 的
        // show_tree_menu 分支），底部不再一堆小按钮。
        let tree_toolbar: View = if self.tab == WorkspaceTab::Cad {
            Grid::new().grid_row(3).into()
        } else {
            Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Pixel(44.0)])
                .column_spacing(4.0)
                .grid_row(3)
                .children((
                    small_btn(context, "＋ 新建", AppMsg::ToggleTreeMenu).grid_column(0),
                    small_btn(context, "⋯", AppMsg::ToggleTreeMenu).grid_column(1),
                ))
                .into()
        };
        let tree_bottom: View = Grid::new().grid_row(5).height(0.0).into();

        let sidebar = Grid::new()
            .rows([
                GridLength::Star(top_tree_ratio),
                GridLength::Pixel(8.0),
                GridLength::Star(bot_const_ratio),
            ])
            .grid_column(0)
            .children((
                round_stretch(
                    pal.sidebar_bg,
                    pal.border,
                    Thickness::uniform(8.0),
                    8.0,
                    Grid::new()
                        .rows([
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::Auto,
                            GridLength::Star(1.0),
                            GridLength::Auto,
                        ])
                        .row_spacing(6.0)
                        .children((
                            themed_text_box(&pal)
                                .text(self.doc.project_name.as_str())
                                .on_text_changed(context.callback(msg_project_name))
                                .grid_row(0),
                            // v1.2.0 P1-10 图纸页独立筛选；计算书不显示左栏搜索
                            Grid::new()
                                .grid_row(1)
                                .children((if self.tab == WorkspaceTab::Cad {
                                    themed_text_box(&pal)
                                        .placeholder_text("筛选图幅/图层...")
                                        .text(self.cad_search.as_str())
                                        .on_text_changed(context.callback(|t: Rc<str>| {
                                            AppMsg::EditCadSearch(t.to_string())
                                        }))
                                        .into()
                                } else {
                                    <Grid as Into<View>>::into(Grid::new())
                                },)),
                            Grid::new()
                                .columns([GridLength::Star(1.0), GridLength::Auto])
                                .grid_row(2)
                                .children((
                                    TextBlock::new()
                                        .text(if self.tab == WorkspaceTab::Cad {
                                            "图幅列表"
                                        } else {
                                            "计算表 / 分部目录"
                                        })
                                        .foreground(fg_mut.clone())
                                        .font_size(11.5)
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(0),
                                    Button::new()
                                        .resource_overrides(btn_feedback(&pal))
                                        .padding(Thickness::new(6.0, 2.0, 6.0, 2.0))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt("收起", pal.text_acc))
                                        .on_click(context.message(AppMsg::ToggleSidebar))
                                        .grid_column(1),
                                )),
                            tree_toolbar,
                            ScrollViewer::new()
                                .grid_row(4)
                                .content(StackPanel::new().spacing(0.0).children(tree_nav_btns)),
                            tree_bottom,
                        )),
                )
                .grid_row(0),
                Border::new()
                    .background(Brush::Solid(handle_col(3)))
                    .height(if matches!(self.drag_preview, Some((3, ..))) {
                        5.0
                    } else {
                        3.0
                    })
                    .corner_radius(CornerRadius::uniform(2.0))
                    .margin(Thickness::new(36.0, 2.0, 36.0, 2.0))
                    .grid_row(1),
                round_stretch(
                    pal.sidebar_bg,
                    pal.border,
                    Thickness::uniform(8.0),
                    8.0,
                    Grid::new()
                        .rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0)])
                        .row_spacing(4.0)
                        .children((
                            Grid::new()
                                .columns([GridLength::Star(1.0), GridLength::Auto])
                                .grid_row(0)
                                .children((
                                    TextBlock::new()
                                        .text("常用常量")
                                        .foreground(fg_mut.clone())
                                        .font_size(11.5)
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(0),
                                    Button::new()
                                        .resource_overrides(btn_feedback(&pal))
                                        .padding(Thickness::new(6.0, 2.0, 6.0, 2.0))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt_small(
                                            if eff_show_constants {
                                                "收起 ▲"
                                            } else {
                                                "展开 ▼"
                                            },
                                            pal.text_acc,
                                        ))
                                        .on_click(context.message(AppMsg::ToggleConstants))
                                        .grid_column(1),
                                )),
                            // beta.9 常量操作行：新建/删除/导出常量
                            // （三钮均分内宽，最窄 200/3=64，
                            // 「新建常量」4字 50 不裁切）
                            Grid::new()
                                .columns([
                                    GridLength::Star(1.0),
                                    GridLength::Star(1.0),
                                    GridLength::Star(1.0),
                                ])
                                .column_spacing(4.0)
                                .grid_row(1)
                                .children((
                                    small_btn(context, "新建常量", AppMsg::NewConst).grid_column(0),
                                    small_btn(context, "删除常量", AppMsg::DeleteConst)
                                        .grid_column(1),
                                    small_btn(context, "导出常量", AppMsg::ExportConsts)
                                        .grid_column(2),
                                )),
                            {
                                let const_body: View = if eff_show_constants {
                                    ScrollViewer::new()
                                        .grid_row(2)
                                        .content(
                                            StackPanel::new().spacing(0.0).children(const_views),
                                        )
                                        .into()
                                } else {
                                    TextBlock::new()
                                        .text(if narrow && self.settings.show_constants {
                                            "窄屏自动折叠（拉宽窗口恢复）"
                                        } else {
                                            "已折叠"
                                        })
                                        .foreground(fg_mut.clone())
                                        .font_size(11.0)
                                        .grid_row(2)
                                        .into()
                                };
                                const_body
                            },
                        )),
                )
                .grid_row(2),
            ));

        // 扫描 PDF 手动量测横幅（图纸页两分支共用一份 View）：
        // 明确无矢量几何/无底图，引导创建手动量测图纸+校准+描量测，
        // 也可关闭后转 DXF/DWG 重新导入。
        let scan_banner: View = match &self.scan_pdf_notice {
            Some((name, err)) => round_card(
                pal.grp1_bg,
                pal.warn,
                Thickness::new(10.0, 7.0, 10.0, 7.0),
                8.0,
                StackPanel::new().spacing(5.0).children((
                    TextBlock::new()
                        .text(format!(
                            "扫描 PDF 手动量测：「{name}」仅含图片、无矢量几何（{err}），不能自动取量；可对照原 PDF 手动量测：①创建手动量测图纸 ②两点校准比例 ③测长/描面积。或转 PNG/JPG 导入作底图后 OCR 识别文字，或转 DXF/DWG 后重新导入自动取量。"
                        ))
                        .foreground(Brush::Solid(pal.warn))
                        .font_size(12.0)
                        .text_wrapping(TextWrapping::Wrap),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(5.0)
                        .children((
                            Button::new().resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(pal.btn_active_bg))
                                .content(btn_txt_bold("创建手动量测图纸", pal.sel_text))
                                .on_click(context.message(AppMsg::CreateManualSheet)),
                            Button::new().resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(pal.btn_bg))
                                .content(btn_txt("在当前图纸校准/描量测", pal.text_pri))
                                .on_click(context.message(AppMsg::ToggleCalib)),
                            Button::new().resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(pal.btn_bg))
                                .content(btn_txt("关闭提示", pal.text_pri))
                                .on_click(context.message(AppMsg::DismissScanPdfNotice)),
                        )),
                )),
            )
            .into(),
            None => Grid::new().into(),
        };

        // 1.3.0第2批 行详情右栏（计算书页填充，余页空）
        let mut detail_rail: View = Grid::new().grid_column(4).into();
        // 3. 中央主区
        let center_workspace: Grid = match self.tab {
            WorkspaceTab::TreeTable => {
                let focus_range = if self.focus_only { self.focus_group_idx.map(|g| self.branch_range(g)) } else { None };
                let filter_btns: Vec<View> = [RowStatusFilter::All, RowStatusFilter::Pending, RowStatusFilter::Error]
                    .into_iter().map(|f| {
                        let active = self.row_status_filter == f;
                        Button::new().resource_overrides(if active { btn_feedback_sel(&pal) } else { if active { btn_feedback_sel(&pal) } else { btn_feedback(&pal) } }).background(Brush::Solid(if active { pal.sel_bg } else { pal.btn_bg }))
                            .content(btn_txt(f.label(), if active { pal.sel_text } else { pal.text_pri }))
                            .on_click(context.message(AppMsg::SetRowStatusFilter(f))).into()
                    }).collect();
                // 工程参数表编辑区：层高/墙厚/保温系数等存 doc.parameters，
                // 公式引用参数名联动（core 参数模型）。
                // beta.9 参数面板限高内滚（约客户区高 40%，
                // 180..320）+ 明显收起按钮：展开时表格仍可见可
                // 操作，不再 13 行参数占满整个计算表区
                let params_max_h = if self.client_size_dip.1 > 0.0 {
                    (self.client_size_dip.1 * 0.40).clamp(180.0, 320.0)
                } else {
                    260.0
                };
                let params_panel: View = if self.show_params {
                    let mut items: Vec<View> = vec![
                        Grid::new()
                            .columns([GridLength::Star(1.0), GridLength::Auto])
                            .children((
                                TextBlock::new()
                                    .text(format!(
                                        "工程参数（{} 项，改值后引用参数名的公式自动联动）",
                                        self.doc.parameters.len()
                                    ))
                                    .foreground(fg_acc.clone())
                                    .font_size(12.0)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(0),
                                Button::new()
                                    .resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .padding(Thickness::new(8.0, 2.0, 8.0, 2.0))
                                    .content(btn_txt_small("收起 ▲", pal.text_acc))
                                    .on_click(context.message(AppMsg::ToggleParamsPanel))
                                    .grid_column(1),
                            ))
                            .into(),
                    ];
                    let mut preset_btns: Vec<View> = vec![
                        TextBlock::new()
                            .text("添加预设：")
                            .foreground(fg_acc.clone())
                            .font_size(12.0)
                            .vertical_alignment(VerticalAlignment::Center)
                            .into(),
                    ];
                    for (pi, (pname, pval, punit, _)) in PARAM_PRESETS.iter().enumerate() {
                        let exists =
                            self.doc.parameters.iter().any(|p| p.name.trim() == *pname);
                        preset_btns.push(
                            Button::new().resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(if exists {
                                    pal.btn_active_bg
                                } else {
                                    pal.btn_bg
                                }))
                                .content(btn_txt_small(
                                    &format!(
                                        "{}{pname}={pval}{punit}",
                                        if exists { "✓" } else { "+" }
                                    ),
                                    if exists { pal.sel_text } else { pal.text_pri },
                                ))
                                .on_click(context.message(AppMsg::AddProjectParam(pi)))
                                .into(),
                        );
                    }
                    preset_btns.push(
                        Button::new().resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(pal.btn_bg))
                            .content(btn_txt_small("+自定义参数", pal.text_pri))
                            .on_click(context.message(AppMsg::AddProjectParam(usize::MAX)))
                            .into(),
                    );
                    items.push(
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(4.0)
                            .children(preset_btns)
                            .into(),
                    );
                    if self.doc.parameters.is_empty() {
                        items.push(
                            TextBlock::new()
                                .text("暂无工程参数：点上方预设添加（如层高/墙厚），生成构件计算式时会自动引用。")
                                .foreground(fg_mut.clone())
                                .font_size(11.5)
                                .into(),
                        );
                    }
                    // core 校验：重名/非法参数名/非有限值
                    for problem in self.doc.validate_parameters() {
                        items.push(
                            TextBlock::new()
                                .text(format!("⚠ {problem}"))
                                .foreground(Brush::Solid(pal.warn))
                                .font_size(11.5)
                                .text_wrapping(TextWrapping::Wrap)
                                .into(),
                        );
                    }
                    for (i, param) in self.doc.parameters.iter().enumerate() {
                        let value_text = self
                            .param_value_drafts
                            .get(i)
                            .cloned()
                            .unwrap_or_else(|| format!("{}", param.value));
                        let value_bad = value_text.trim().parse::<f64>().is_err();
                        items.push(
                            Grid::new()
                                .columns([
                                    GridLength::Pixel(104.0),
                                    GridLength::Pixel(84.0),
                                    GridLength::Pixel(52.0),
                                    GridLength::Pixel(64.0),
                                    GridLength::Star(1.0),
                                    GridLength::Pixel(52.0),
                                ])
                                .column_spacing(4.0)
                                .children((
                                    themed_text_box(&pal)
                                        .placeholder_text("参数名")
                                        .text(param.name.as_str())
                                        .on_text_changed(context.callback(
                                            move |t: Rc<str>| {
                                                AppMsg::EditProjectParam(i, 0, t.to_string())
                                            },
                                        ))
                                        .grid_column(0),
                                    themed_text_box(&pal)
                                        .placeholder_text("参数值")
                                        .text(value_text.as_str())
                                        .on_text_changed(context.callback(
                                            move |t: Rc<str>| {
                                                AppMsg::EditProjectParam(i, 1, t.to_string())
                                            },
                                        ))
                                        .grid_column(1),
                                    themed_text_box(&pal)
                                        .placeholder_text("单位")
                                        .text(param.unit.as_str())
                                        .on_text_changed(context.callback(
                                            move |t: Rc<str>| {
                                                AppMsg::EditProjectParam(i, 2, t.to_string())
                                            },
                                        ))
                                        .grid_column(2),
                                    themed_text_box(&pal)
                                        .placeholder_text("分组")
                                        .text(param.group.as_str())
                                        .on_text_changed(context.callback(
                                            move |t: Rc<str>| {
                                                AppMsg::EditProjectParam(i, 4, t.to_string())
                                            },
                                        ))
                                        .grid_column(3),
                                    themed_text_box(&pal)
                                        .placeholder_text(if value_bad {
                                            "⚠ 参数值不是有效数值，未生效"
                                        } else {
                                            "说明"
                                        })
                                        .text(param.note.as_str())
                                        .on_text_changed(context.callback(
                                            move |t: Rc<str>| {
                                                AppMsg::EditProjectParam(i, 3, t.to_string())
                                            },
                                        ))
                                        .grid_column(4),
                                    Button::new().resource_overrides(btn_feedback_danger(&pal))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt_small("删除", pal.text_pri))
                                        .on_click(
                                            context.message(AppMsg::DeleteProjectParam(i)),
                                        )
                                        .grid_column(5),
                                ))
                                .into(),
                        );
                    }
                    round_card(
                        pal.grp1_bg,
                        pal.border,
                        Thickness::new(8.0, 6.0, 8.0, 6.0),
                        8.0,
                        ScrollViewer::new()
                            .max_height(params_max_h)
                            .content(StackPanel::new().spacing(3.0).children(items)),
                    )
                    .into()
                } else {
                    Grid::new().into()
                };
                // beta.5 公式检查按结果着色：状态源 check_ran +
                // check_issues（run_formula_check 缓存，文档改动
                // 经 push_undo 作废回未检查）。错误浅红/红边/
                // 红字；警告（无错误）琥珀；无问题普通白底 +
                // 绿 ✓；未检查普通白底。深色对应。
                let check_errs = self.check_issues.iter().filter(|i| i.is_error()).count();
                let (_check_bg, _check_feedback, _check_label, _check_text, _check_ok) =
                    if !self.check_ran {
                        (pal.btn_bg, btn_feedback_plain(&pal), "公式检查", pal.text_pri, false)
                    } else if check_errs > 0 {
                        (
                            pal.check_err_bg,
                            btn_feedback_tint(
                                pal.check_err_bg,
                                pal.check_err_border,
                                pal.danger_hover_bg,
                                pal.danger_pressed_bg,
                            ),
                            "公式检查 ✕",
                            pal.check_err_text,
                            false,
                        )
                    } else if !self.check_issues.is_empty() {
                        (
                            pal.amber_bg,
                            btn_feedback_tint(
                                pal.amber_bg,
                                pal.amber_border,
                                pal.check_warn_hover_bg,
                                pal.check_warn_hover_bg,
                            ),
                            "公式检查 ⚠",
                            pal.amber_text,
                            false,
                        )
                    } else {
                        (pal.btn_bg, btn_feedback_plain(&pal), "公式检查", pal.text_pri, true)
                    };
                // 1.3.0 工具行一行：+明细（本页唯一蓝色主按钮）、
                // +分部、复制、删除、⋯更多（浮层菜单，不占第二行）、
                // 搜索、全部/待核对/错误。公式检查/标已核对/工程
                // 参数/升降级/列开关等收进 ⋯ 浮层（见 menu_overlay）。
                let table_cmd_bar = round_card(
                    pal.toolbar_bg, pal.border, Thickness::new(8.0, 5.0, 8.0, 5.0), 8.0,
                    StackPanel::new().spacing(4.0).children((
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                        Button::new().resource_overrides(btn_feedback_cta(&pal)).background(Brush::Solid(pal.cta_bg)).content(btn_txt_bold("+明细", pal.cta_text)).on_click(context.message(AppMsg::AddItemRow)),
                        Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("+分部", pal.text_pri)).on_click(context.message(AppMsg::AddGroupRow)),
                        Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(Color::transparent())).content(btn_txt("复制", pal.text_pri)).on_click(context.message(AppMsg::DuplicateSelectedRow)),
                        Button::new().resource_overrides(btn_feedback_danger(&pal)).background(Brush::Solid(Color::transparent())).content(btn_txt("删除", pal.danger_text)).on_click(context.message(AppMsg::DeleteSelectedRow)),
                        Button::new().resource_overrides(if self.show_more_buttons { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if self.show_more_buttons { pal.sel_bg } else { Color::transparent() })).content(btn_txt("⋯ 更多", if self.show_more_buttons { pal.sel_text } else { pal.text_pri })).on_click(context.message(AppMsg::ToggleMoreButtons)),
                        themed_text_box(&pal).placeholder_text("搜索名称/公式/来源…").text(self.row_search.as_str())
                            .on_text_changed(context.callback(msg_row_search)).width(170.0),
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(2.0).children(filter_btns),
                        TextBlock::new().text(if self.row_search.trim().is_empty() && self.row_status_filter == RowStatusFilter::All { String::new() } else { "筛选中".into() })
                            .foreground(fg_mut.clone()).font_size(11.0).vertical_alignment(VerticalAlignment::Center),
                    )),
                    params_panel,
                    )),
                ).grid_row(0);

                let sel_row_ref = self.selected_row_idx.and_then(|i| self.doc.rows.get(i));
                let sel_code = self.selected_row_idx.and_then(|i| evals.get(i)).map(|e| e.tree_code.as_str()).unwrap_or("--");
                let has_source = sel_row_ref.is_some_and(|r| r.source_measurement_id.is_some() || r.seg.is_some());
                let locate_btn: View = if has_source {
                    Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("在图纸中定位", pal.sel_text)).on_click(context.message(AppMsg::LocateSelectedSource)).into()
                } else { TextBlock::new().text("").into() };

                let sel_idx_for_status = self.selected_row_idx.unwrap_or(usize::MAX);
                let status_row: View = match sel_row_ref {
                    Some(r) if r.kind == RowKind::Item => {
                        let cur = r.effective_review_status(self.selected_row_idx.and_then(|i| evals.get(i)).map(|e| e.subtotal.is_err()).unwrap_or(false));
                        let mut btns: Vec<View> = vec![
                            TextBlock::new().text(format!("{}{}", cur.label(), if r.locked { " 🔒" } else { "" }))
                                .foreground(if cur == ReviewStatus::Error || cur == ReviewStatus::ManualOverride { Brush::Solid(pal.warn) } else { fg_mut.clone() })
                                .font_size(11.5).vertical_alignment(VerticalAlignment::Center).into(),
                        ];
                        for st in [ReviewStatus::Pending, ReviewStatus::Verified, ReviewStatus::ManualOverride, ReviewStatus::FormulaOnly] {
                            // beta.9 只当前有效状态选中态，另一普通态
                            // （旧版按存储状态判，手动覆盖/错误时与
                            // 有效状态不一致，看似双高亮）
                            let active = cur == st;
                            btns.push(Button::new().resource_overrides(if active { btn_feedback_sel(&pal) } else { if active { btn_feedback_sel(&pal) } else { btn_feedback(&pal) } }).background(Brush::Solid(if active { pal.sel_bg } else { pal.btn_bg }))
                                .content(btn_txt_small(st.label(), if active { pal.sel_text } else { pal.text_pri }))
                                .on_click(context.message(AppMsg::SetRowReviewStatus(sel_idx_for_status, st))).into());
                        }
                        btns.push(Button::new().resource_overrides(if r.locked { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if r.locked { pal.btn_active_bg } else { pal.btn_bg }))
                            .content(btn_txt_small(if r.locked { "解锁" } else { "锁定" }, if r.locked { pal.sel_text } else { pal.text_pri }))
                            .on_click(context.message(AppMsg::ToggleRowLocked(sel_idx_for_status))).into());
                        // beta.7 不计标志切换（状态区小按钮，选中档
                        // 浅蓝表示已不计；行内灰字+不计徽标同步）
                        btns.push(Button::new().resource_overrides(if r.exclude_from_total { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if r.exclude_from_total { pal.btn_active_bg } else { pal.btn_bg }))
                            .content(btn_txt_small(if r.exclude_from_total { "✓不计" } else { "不计" }, if r.exclude_from_total { pal.sel_text } else { pal.text_pri }))
                            .on_click(context.message(AppMsg::ToggleRowExclude(sel_idx_for_status))).into());
                        StackPanel::new().spacing(4.0).children(btns).into()
                    }
                    Some(r) => {
                        // beta.34 选中分部显示小计摘要（fx 固定高内）
                        let ev = self.selected_row_idx.and_then(|i| evals.get(i));
                        let totals = ev.map(|e| e.group_totals.iter().map(|(u, v)| format!("{} {u}", fmt_qty(*v, d))).collect::<Vec<_>>().join(" | ")).unwrap_or_default();
                        TextBlock::new().text(format!("分部小计：{}{}", r.name.split('#').next().unwrap_or(&r.name), if totals.is_empty() { " —".to_string() } else { format!(" {totals}") }))
                            .foreground(fg_acc.clone()).font_size(11.5).vertical_alignment(VerticalAlignment::Center).into()
                    }
                    None => TextBlock::new().text("未选中行").foreground(fg_mut.clone()).font_size(11.5).into(),
                };
                // beta.34 选中行详情：来源说明+完整备注（备注列只留差异）
                let detail_text: String = match sel_row_ref {
                    Some(r) => {
                        // v1.3.0-beta.1 逐笔行 fx 详情先显段摘要
                        // （L/H/T/标记/确认/人工扣减），再接来源/备注
                        let seg_prefix = match &r.seg {
                            Some(seg) => format!(
                                "{}；算式 {}；右栏「选中」页可改扣减/高度/确认/拆分；",
                                seg_summary_text(seg),
                                r.formula
                            ),
                            None => String::new(),
                        };
                        let src = match (&r.source_measurement_id, &r.source_label) {
                            (Some(id), Some(label)) => format!("来源：{id} · {label}"),
                            (Some(id), None) => format!("来源：{id}"),
                            (None, Some(label)) => format!("来源：{label}"),
                            (None, None) => "来源：无（手动/公式）".into(),
                        };
                        if r.note.trim().is_empty() { format!("{seg_prefix}{src}") } else { format!("{seg_prefix}{src}；备注：{}", r.note) }
                    }
                    None => String::new(),
                };
                // beta.9 公式自动补全下拉：公式输入框下方最多 8 条
                // （工程参数名 + 量测变量 id + 内置函数，core
                // formula_completions；光标取文本末尾近似，与点击插入
                // apply_completion 口径一致）。末尾片段为空/纯数字/
                // 唯一候选已与末尾片段完全一致时不显示，避免常驻占高。
                let chips_view: View = {
                    let param_names: Vec<String> = self
                        .doc
                        .parameters
                        .iter()
                        .map(|p: &ProjectParameter| p.name.clone())
                        .collect();
                    let meas_names: Vec<String> = self
                        .doc
                        .measurements
                        .iter()
                        .map(|m: &MeasurementRecord| m.id.clone())
                        .collect();
                    let fragment: String = self
                        .draft
                        .formula
                        .chars()
                        .rev()
                        .take_while(|c: &char| c.is_alphanumeric() || *c == '_')
                        .collect::<Vec<char>>()
                        .into_iter()
                        .rev()
                        .collect();
                    let cursor: usize = self.draft.formula.len();
                    // 末尾片段为空（以运算符/括号/[注释] 结尾）时不显示：
                    // 生成行公式多以 [注释] 结尾，常驻下拉会挤占表格高度；
                    // 输入首个字母/中文后即触发补全。
                    let all_items: Vec<gcsp_core::formula::CompletionItem> =
                        if self.selected_is_group() || fragment.is_empty() {
                            Vec::new()
                        } else {
                            formula_completions(
                                &self.draft.formula,
                                cursor,
                                &param_names,
                                &meas_names,
                            )
                        };
                    let items: Vec<gcsp_core::formula::CompletionItem> =
                        if all_items.len() == 1
                            && all_items[0].text.eq_ignore_ascii_case(&fragment)
                        {
                            Vec::new()
                        } else {
                            all_items.into_iter().take(8).collect()
                        };
                    if items.is_empty() {
                        // beta.34 fx 固定高：无补全时显示来源详情行
                        TextBlock::new().text("公式补全：输入公式字母后出现候选")
                            .foreground(fg_mut.clone()).font_size(11.0)
                            .text_wrapping(TextWrapping::Wrap).into()
                    } else {
                        // 补全改横向 chips 占详情行高度，表格不上下跳
                        let mut btns: Vec<View> = vec![TextBlock::new()
                            .text("补全：")
                            .foreground(fg_mut.clone()).font_size(11.0)
                            .vertical_alignment(VerticalAlignment::Center).into()];
                        for item in items.into_iter().take(5) {
                            let chosen: String = item.text.clone();
                            btns.push(
                                Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .padding(Thickness::new(6.0, 2.0, 6.0, 2.0))
                                    .content(btn_txt_small(&item.text, pal.text_pri))
                                    .on_click(context.message(AppMsg::ApplyFormulaCompletion(chosen)))
                                    .into(),
                            );
                        }
                        StackPanel::new().spacing(4.0).children(btns).into()
                    }
                };
                // beta.34 fx 卡片高度固定（公式46+编码行32+详情20+
                // 间距/内衬），选中分部/明细切换表格不上下跳；
                // 长公式在固定框内换行滚动查看
                // 1.3.0 公式区一行：单元格编号、公式、结果、状态小
                // 按钮（编码/特征移 ⋯ 浮层，第2批进右栏详情）。
                let fx_h = 34.0;
                let fx_long = self.draft.formula.chars().count() > 90;
                let fx_bar_inner = round_card(
                    pal.surface_bg, pal.border, Thickness::new(8.0, 4.0, 8.0, 4.0), 8.0,
                    Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto, GridLength::Auto, GridLength::Auto]).column_spacing(8.0).children((
                        TextBlock::new().text(format!("fx  [{sel_code}]")).foreground(fg_acc.clone()).font_size(12.5).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                        themed_text_box(&pal)
                            .placeholder_text(if self.selected_is_group() { "分部行：小计见状态区摘要，明细公式在各明细行编辑" } else { "长公式栏：支持 [注释]、5%、SIND(角度)、PRISMOID(...)、D01_M001 来源变量" })
                            .text(if self.selected_is_group() { "" } else { self.draft.formula.as_str() })
                            .text_wrapping(TextWrapping::Wrap)
                            .accepts_return(false)
                            .height(fx_h).min_height(fx_h).max_height(fx_h)
                            .on_text_changed(context.callback(msg_edit_formula)).grid_column(1),
                        TextBlock::new().text(self.fx_status_text()).foreground(if sel_row_ref.map(|r| r.manual_override).unwrap_or(false) { Brush::Solid(pal.warn) } else { fg_acc.clone() }).font_size(12.5).vertical_alignment(VerticalAlignment::Center).grid_column(2),
                        Grid::new().grid_column(3),
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).grid_column(4).children(( locate_btn, if fx_long { Button::new().resource_overrides(if self.fx_expanded { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if self.fx_expanded { pal.sel_bg } else { Color::transparent() })).content(btn_txt(if self.fx_expanded { "⌃" } else { "⌄ 全文" }, if self.fx_expanded { pal.sel_text } else { pal.text_acc })).on_click(context.message(AppMsg::ToggleFxExpand)).into() } else { <Grid as Into<View>>::into(Grid::new()) }, )),
                    )),
                ).height(54.0).min_height(54.0).max_height(54.0).grid_row(1);
                let fx_bar: View = if self.doc.rows.is_empty() && sel_row_ref.is_none() { Grid::new().height(0.0).min_height(0.0).max_height(0.0).grid_row(1).into() } else { fx_bar_inner.into() };

                // 1.3.0第2批 行详情右栏264px可收起：状态/编码/
                // 特征/备注/来源/锁定/不计/补全chips全在此，
                // 表格只留算量内容；收起为36px条（root列宽同步）。
                detail_rail = if !self.show_detail_rail {
                    round_stretch(pal.sidebar_bg, pal.border, Thickness::uniform(4.0), 8.0,
                        Grid::new().children((Button::new().resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(Color::transparent()))
                            .padding(Thickness::new(0.0, 8.0, 0.0, 8.0))
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .vertical_alignment(VerticalAlignment::Top)
                            .content(TextBlock::new().text("«\n行\n详\n情")
                                .foreground(Brush::Solid(pal.text_acc)).font_size(12.5)
                                .horizontal_alignment(HorizontalAlignment::Center))
                            .on_click(context.message(AppMsg::ToggleDetailRail)),)))
                    .grid_column(4).into()
                } else {
                    let rail_label = |t: &str| TextBlock::new().text(t.to_string())
                        .foreground(fg_mut.clone()).font_size(11.5)
                        .font_weight(FontWeight::SEMI_BOLD)
                        .margin(Thickness::new(0.0, 8.0, 0.0, 0.0));
                    round_stretch(pal.sidebar_bg, pal.border, Thickness::uniform(10.0), 8.0,
                        Grid::new().rows([GridLength::Auto, GridLength::Star(1.0)]).children((
                            Grid::new().columns([GridLength::Star(1.0), GridLength::Auto]).grid_row(0).children((
                                TextBlock::new().text(format!("行详情 [{sel_code}]")).foreground(fg_pri.clone())
                                    .font_size(13.0).font_weight(FontWeight::SEMI_BOLD)
                                    .vertical_alignment(VerticalAlignment::Center).grid_column(0),
                                Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(Color::transparent()))
                                    .content(btn_txt("收起 »", pal.text_acc))
                                    .on_click(context.message(AppMsg::ToggleDetailRail)).grid_column(1),
                            )),
                            ScrollViewer::new().grid_row(1).content(
                                StackPanel::new().spacing(5.0)
                                    .margin(Thickness::new(0.0, 0.0, 12.0, 0.0))
                                    .children((
                                        rail_label("状态 / 锁定 / 不计"),
                                        status_row,
                                        rail_label("项目编码"),
                                        themed_text_box(&pal).placeholder_text("如 010401001001")
                                            .text(self.draft.item_code.as_str())
                                            .on_text_changed(context.callback(msg_edit_item_code)),
                                        rail_label("项目特征"),
                                        themed_text_box(&pal).placeholder_text("如 240厚页岩砖，M5砂浆")
                                            .text(self.draft.item_feature.as_str())
                                            .on_text_changed(context.callback(msg_edit_item_feature)),
                                        rail_label("备注"),
                                        themed_text_box(&pal).placeholder_text("备注")
                                            .text(self.draft.note.as_str())
                                            .on_text_changed(context.callback(msg_edit_note)),
                                        rail_label("来源"),
                                        TextBlock::new().text(detail_text.as_str())
                                            .foreground(fg_mut.clone()).font_size(11.5)
                                            .text_wrapping(TextWrapping::Wrap),
                                        rail_label("公式补全"),
                                        chips_view,
                                    )),
                            ),
                        )))
                    .grid_column(4).into()
                };

                // 公式检查结果条（点「公式检查」后显示，可定位行）
                // beta.34 无问题只在按钮显示 ✓，不常驻一行
                // beta.9 检查结果限高滚动 + 关闭按钮（按钮结果
                // 色保留，重新点公式检查再展开），表格不被挤没
                let check_max_h = if self.client_size_dip.1 > 0.0 {
                    (self.client_size_dip.1 * 0.28).clamp(120.0, 220.0)
                } else {
                    170.0
                };
                let check_panel: View = if self.check_ran
                    && !self.check_issues.is_empty()
                    && !self.check_panel_hidden
                {
                    let errs = self.check_issues.iter().filter(|i| i.is_error()).count();
                    let warns = self.check_issues.len() - errs;
                    let mut items: Vec<View> = vec![
                        Grid::new()
                            .columns([GridLength::Star(1.0), GridLength::Auto])
                            .children((
                                TextBlock::new()
                                    .text(format!(
                                        "公式检查：{errs} 个错误、{warns} 个警告（点「定位」跳到对应行）"
                                    ))
                                    .foreground(if errs > 0 {
                                        Brush::Solid(pal.warn)
                                    } else {
                                        fg_acc.clone()
                                    })
                                    .font_size(12.0)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(0),
                                Button::new()
                                    .resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .padding(Thickness::new(8.0, 2.0, 8.0, 2.0))
                                    .content(btn_txt_small("关闭 ✕", pal.text_acc))
                                    .on_click(context.message(AppMsg::DismissCheckPanel))
                                    .grid_column(1),
                            ))
                            .into(),
                    ];
                    for (ii, issue) in self.check_issues.iter().take(50).enumerate() {
                        let row_txt = issue.row_index.map(|r| format!("第{}行 ", r + 1)).unwrap_or_default();
                        items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                            TextBlock::new().text(format!("[{}·{}] {row_txt}{}", issue.severity.label(), issue.kind.label(), issue.message))
                                .foreground(if issue.is_error() { Brush::Solid(pal.warn) } else { fg_pri.clone() })
                                .font_size(11.5).vertical_alignment(VerticalAlignment::Center),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("定位", pal.text_acc))
                                .on_click(context.message(AppMsg::LocateIssue(ii))),
                        )).into());
                    }
                    if self.check_issues.len() > 50 {
                        items.push(TextBlock::new().text(format!("（共 {} 条，只显示前 50 条）", self.check_issues.len()))
                            .foreground(fg_mut.clone()).font_size(11.0).into());
                    }
                    round_card(
                        pal.grp1_bg,
                        if errs > 0 {
                            pal.check_err_border
                        } else {
                            pal.border
                        },
                        Thickness::new(8.0, 6.0, 8.0, 6.0),
                        8.0,
                        ScrollViewer::new()
                            .max_height(check_max_h)
                            .content(StackPanel::new().spacing(3.0).children(items)),
                    )
                    .grid_row(2)
                    .into()
                } else {
                    Grid::new().grid_row(2).into()
                };

                // beta.31 表头列界高亮：悬停 2px、拖拽中 3px 竖线
                // （旧版无任何显示，用户不知道哪条线可拖/拖的是哪列）；
                // 高亮层在透明覆盖层之下，不挡指针。
                let col_active_idx = self.col_drag.map(|(i, _, _)| i).or(self.col_hover);
                let col_highlight: View = match col_active_idx {
                    Some(idx) => {
                        // beta.36 高亮竖线与渲染/命中同口径十列宽
                        // （含公式剩余宽、隐藏列 0），竖线压在真实列界上
                        let pos = idx.min(10); // 拖拽 id 即显示列序（beta.7 十一列）
                        let boundary_x = table_col_boundaries(&table_widths)[pos];
                        let line_w = if self.col_drag.is_some() { 3.0 } else { 2.0 };
                        Border::new()
                            .background(Brush::Solid(pal.sel_bar))
                            .width(line_w)
                            .horizontal_alignment(HorizontalAlignment::Left)
                            .margin(Thickness::new(
                                (boundary_x - line_w / 2.0).max(0.0),
                                0.0,
                                0.0,
                                0.0,
                            ))
                            .into()
                    }
                    None => Grid::new().into(),
                };
                let list_header = Grid::new().grid_row(3).height(30.0).children((
                    Border::new().background(Brush::Solid(pal.header_bg)).border_brush(Brush::Solid(pal.border)).border_thickness(Thickness::uniform(1.0)),
                    Grid::new().columns(cols).width(table_total_w).horizontal_alignment(HorizontalAlignment::Left).children((
                        lined_cell(0, "编号", pal.text_acc, HorizontalAlignment::Left, pal.grid_line, true),
                        lined_cell(1, "项目名称", pal.text_acc, HorizontalAlignment::Left, pal.grid_line, true),
                        lined_cell(2, if self.settings.show_location_col { "部位" } else { "" }, pal.text_acc, HorizontalAlignment::Left, pal.grid_line, true),
                        lined_cell(3, "计算公式", pal.text_acc, HorizontalAlignment::Left, pal.grid_line, true),
                        lined_cell(4, "件数", pal.text_acc, HorizontalAlignment::Center, pal.grid_line, true),
                        lined_cell(5, "单位", pal.text_acc, HorizontalAlignment::Center, pal.grid_line, true),
                        lined_cell(6, "工程量", pal.text_acc, HorizontalAlignment::Right, pal.grid_line, true),
                        lined_cell(7, "引用", pal.text_acc, HorizontalAlignment::Center, pal.grid_line, true),
                        lined_cell(8, if show_source_col { "来源" } else { "" }, pal.text_acc, HorizontalAlignment::Left, pal.grid_line, true),
                        lined_cell(9, "状态", pal.text_acc, HorizontalAlignment::Center, pal.grid_line, true),
                        lined_cell(10, "备注", pal.text_acc, HorizontalAlignment::Left, pal.grid_line, false),
                    )),
                    col_highlight,
                    // beta.4 拖表头竖线调列宽：透明覆盖层捕获指针，按列界
                    // 位置判定。beta.31：列界悬停/拖拽时光标变左右拖拽
                    // 形状；移动事件合并（msg_col_moved）；移出清悬停。
                    Border::new().background(Brush::Solid(Color::transparent()))
                        .capture_pointer_on_press(true)
                        .pointer_cursor(if col_active_idx.is_some() {
                            InputSystemCursorShape::SizeWestEast
                        } else {
                            InputSystemCursorShape::Arrow
                        })
                        .on_pointer_pressed(context.callback(|info: PointerEventInfo| AppMsg::ColDragPressed(info.x)))
                        .on_pointer_moved(context.callback(msg_col_moved))
                        .on_pointer_released(context.callback(|info: PointerEventInfo| AppMsg::ColDragReleased(info.x)))
                        .on_pointer_exited(context.callback(|_info: PointerEventInfo| AppMsg::ColDragExited)),
                ));

                let cur_unit_idx = UNIT_OPTIONS.iter().position(|&u| u == self.draft.unit.trim());
                // 搜索/状态筛选（beta.4）：只过滤已算 evals，
                // 不重算公式/汇总，core 单遍扫描（旧 O(n²) 分组扫）
                let query = self.row_search.trim().to_lowercase();
                let visible_idx: Vec<usize> = filter_visible_rows(
                    &self.doc.rows,
                    evals,
                    match self.row_status_filter {
                        RowStatusFilter::All => None,
                        RowStatusFilter::Pending => Some(ReviewStatus::Pending),
                        RowStatusFilter::ManualOverride => Some(ReviewStatus::ManualOverride),
                        RowStatusFilter::Error => Some(ReviewStatus::Error),
                    },
                    &query,
                    focus_range.clone(),
                );
                // beta.8 当前表只显示本表行；全部总表显示所有表
                let visible_idx: Vec<usize> = if self.show_all_sheets {
                    visible_idx
                } else {
                    visible_idx
                        .into_iter()
                        .filter(|&i| {
                            self.doc.effective_sheet_id(&self.doc.rows[i])
                                == self.doc.active_sheet_id
                        })
                        .collect()
                };
                let table_total = visible_idx.len();
                let table_pages = table_total.div_ceil(TABLE_PAGE_SIZE).max(1);
                let table_page = self.table_page.min(table_pages - 1);
                let page_start = table_page * TABLE_PAGE_SIZE;
                let page_end = (page_start + TABLE_PAGE_SIZE).min(table_total);
                // beta.31 C2 公式列代入显示（本页行）：变量表口径与
                // core evaluate_tree 一致（内置常量 < 工程参数 <
                // 量测代号 < 上方计算行引用代码/R序号，后注入覆盖），
                // 按行序推进、只对本页明细行生成代入串，避免整表
                // 每帧拼串；下方行变量不提前代入（前向引用本就报错）。
                let formula_display: HashMap<usize, String> = {
                    let page_set: HashSet<usize> =
                        visible_idx[page_start..page_end].iter().copied().collect();
                    let mut vars: HashMap<String, f64> = HashMap::new();
                    for (k, v, _) in builtin_constants() {
                        vars.insert(k.to_string(), v);
                    }
                    for (k, v) in parameter_vars(&self.doc.parameters) {
                        vars.insert(k, v);
                    }
                    for m in &self.doc.measurements {
                        vars.insert(m.id.clone(), m.raw_value);
                    }
                    let mut out: HashMap<usize, String> = HashMap::new();
                    let mut seq = 0usize;
                    let page_max = visible_idx[page_start..page_end].iter().max().copied().unwrap_or(0);
                    for (idx, row) in self.doc.rows.iter().enumerate() {
                        if idx > page_max { break; } // 本页之后变量用不上
                        if row.kind != RowKind::Item {
                            continue;
                        }
                        seq += 1;
                        if page_set.contains(&idx) {
                            out.insert(
                                idx,
                                substituted_formula_display(
                                    &row.formula,
                                    &vars,
                                    self.doc.expr_decimals,
                                ),
                            );
                        }
                        if let Some(ev) = evals.get(idx) {
                            if let Ok(sub_val) = ev.subtotal {
                                vars.insert(format!("R{seq}"), sub_val);
                                let vn = row.var_name.trim();
                                if !vn.is_empty() {
                                    vars.insert(vn.to_string(), sub_val);
                                }
                            }
                        }
                    }
                    out
                };
                let mut row_views: Vec<View> = Vec::new();
                // beta.31 C4 空白工程空表提示（无行时指明下一步与示例入口）
                if self.doc.rows.is_empty() {
                    row_views.push(
                        TextBlock::new()
                            .text("空白工程：顶部「导入 DWG/DXF/PDF」导入图纸后自动算量，或点「+明细」手工录入；想先看效果点顶部「打开 ▾」→「打开示例」。")
                            .foreground(fg_mut.clone())
                            .font_size(12.5)
                            .text_wrapping(TextWrapping::Wrap)
                            .margin(Thickness::new(12.0, 16.0, 12.0, 0.0))
                            .into(),
                    );
                }
                // beta.7 可见行序缓存供填充目标计算（筛选时不填
                // 隐藏行）；填充种子/预览高亮集本帧预计算，行循环
                // 只查集，不逐行重算。
                *self.table_visible_cache.borrow_mut() = visible_idx.clone();
                let table_bounds = table_col_boundaries(&table_widths);
                let fill_seeds_view = self.fill_seed_rows();
                let fill_col_pos: Option<u8> = fill_seeds_view.as_ref().map(|(pos, _)| *pos);
                let fill_seed_set: HashSet<usize> = fill_seeds_view
                    .as_ref()
                    .map(|(_, rows)| rows.iter().copied().collect())
                    .unwrap_or_default();
                let fill_handle_row: Option<usize> = fill_seeds_view
                    .as_ref()
                    .and_then(|(_, rows)| rows.iter().max().copied());
                let fill_preview_rows: HashSet<usize> = match (&fill_seeds_view, self.fill_drag) {
                    (Some((_, seeds)), Some((_, count))) if count > 0 => {
                        self.fill_target_rows(seeds, count).into_iter().collect()
                    }
                    _ => HashSet::new(),
                };
                for &idx in &visible_idx[page_start..page_end] {
                    let row = &self.doc.rows[idx];
                    let ev = &evals[idx];
                    let is_sel = self.selected_row_idx == Some(idx);
                    // beta.7 行视图 + 行高先组装，循环尾统一叠加
                    // 单元格选中边框/填充预览/点击覆盖层/填充柄
                    let row_view: View;
                    let this_h: f64;

                    if row.kind == RowKind::Group {
                        let bg = if is_sel { pal.row_sel } else { match row.level { 0 => pal.grp0_bg, 1 => pal.grp1_bg, _ => pal.grp2_bg } };
                        let arrow = if row.collapsed { "▶" } else { "▼" };
                        let (xj_formula, u_txt, q_txt) = if let Some((v, ref u)) = ev.single_unit_sum {
                            let s = fmt_qty(v, d); (format!("XJ[{s}][小计]"), u.clone(), s)
                        } else if !ev.group_totals.is_empty() {
                            (format!("小计: {}", ev.group_totals.iter().map(|(u, v)| format!("{}{u}", fmt_qty(*v, d))).collect::<Vec<_>>().join(" | ")), String::new(), String::new())
                        } else { ("XJ[0][小计]".into(), String::new(), String::new()) };

                        let code_view: View = if is_sel {
                            themed_text_box(&pal).placeholder_text(ev.tree_code.as_str()).text(self.draft.custom_code.as_str()).on_text_changed(context.callback(msg_edit_custom_code)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(1).into()
                        } else {
                            TextBlock::new().text(ev.tree_code.as_str()).foreground(Brush::Solid(pal.text_acc)).font_size(12.0).horizontal_alignment(HorizontalAlignment::Left).vertical_alignment(VerticalAlignment::Center).grid_column(1).into()
                        };
                        let col0 = Grid::new().grid_column(0).children((
                            Grid::new().columns([GridLength::Pixel(24.0), GridLength::Star(1.0)]).children((
                                Button::new().resource_overrides(btn_feedback(&pal)).padding(Thickness::uniform(0.0)).horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(Color::transparent())).content(btn_txt(arrow, pal.text_acc)).on_click(context.message(AppMsg::ToggleGroupCollapse(idx))).grid_column(0),
                                code_view,
                            )),
                            Border::new().background(Brush::Solid(pal.grid_line)).width(1.0).horizontal_alignment(HorizontalAlignment::Right),
                        ));
                        if is_sel {
                            let eg = Grid::new().columns(cols).width(table_total_w).horizontal_alignment(HorizontalAlignment::Left).children((
                                col0,
                                themed_text_box(&pal).text(self.draft.name.as_str()).on_text_changed(context.callback(msg_edit_name)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(1),
                                themed_text_box(&pal).placeholder_text("部位").text(self.draft.location.as_str()).on_text_changed(context.callback(msg_edit_location)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(2),
                                lined_cell(3, &xj_formula, pal.text_acc, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(4, "", pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(5, &u_txt, pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(6, &q_txt, pal.text_qty, HorizontalAlignment::Right, pal.grid_line, true),
                                lined_cell(7, "", pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(8, "", pal.text_mut, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(9, "", pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                themed_text_box(&pal).placeholder_text("备注").text(self.draft.note.as_str()).on_text_changed(context.callback(msg_edit_note)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(10),
                            ));
                            let sel_h = row_h.max(38.0);
                            this_h = sel_h;
                            row_view = Grid::new().height(sel_h).min_height(sel_h).max_height(sel_h).children((Border::new().background(Brush::Solid(bg)), Border::new().background(Brush::Solid(pal.sel_bar)).width(3.0).horizontal_alignment(HorizontalAlignment::Left), eg.height(sel_h).min_height(sel_h).max_height(sel_h), Border::new().background(Brush::Solid(pal.grid_line)).height(1.0).vertical_alignment(VerticalAlignment::Bottom))).into();
                        } else {
                            let rg = Grid::new().columns(cols).width(table_total_w).horizontal_alignment(HorizontalAlignment::Left).children((
                                col0,
                                lined_cell(1, row.name.as_str(), pal.text_pri, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(2, row.location.as_str(), pal.text_mut, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(3, &xj_formula, pal.text_acc, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(4, "", pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(5, &u_txt, pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(6, &q_txt, pal.text_qty, HorizontalAlignment::Right, pal.grid_line, true),
                                lined_cell(7, "", pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(8, "", pal.text_mut, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(9, "", pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(10, &note_diff_display(&row.note), pal.text_mut, HorizontalAlignment::Left, pal.grid_line, false),
                            ));
                            this_h = row_h;
                            row_view = instant_select_row(bg, false, pal.sel_bar, pal.grid_line, row_h, rg, context.message(AppMsg::SelectRow(idx))).into();
                        }
                    } else {
                        let bg = if is_sel { pal.row_sel } else if idx % 2 == 0 { pal.row_even } else { pal.row_odd };
                        let qty_s = match &ev.subtotal { Ok(v) => fmt_qty(*v, d), Err(_) => "错误".into() };
                        // beta.34 备注列只留差异信息，来源说明在 fx 详情
                        let note_display = if row.manual_override {
                            format!("⚠覆盖 {}", note_diff_display(&row.note))
                        } else {
                            note_diff_display(&row.note)
                        };
                        let row_status = row.effective_review_status(ev.subtotal.is_err());
                        let source_txt = row_source_short(row);
                        // beta.7 不计行整行灰字（+状态列不计徽标）
                        let excl = row.exclude_from_total;
                        let name_fg = if excl { pal.text_mut } else { pal.text_pri };
                        let qty_fg = if excl { pal.text_mut } else { pal.text_qty };
                        if is_sel {
                            let eg = Grid::new().columns(cols).width(table_total_w).horizontal_alignment(HorizontalAlignment::Left).children((
                                themed_text_box(&pal).placeholder_text(ev.tree_code.as_str()).text(self.draft.custom_code.as_str()).on_text_changed(context.callback(msg_edit_custom_code)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(0),
                                themed_text_box(&pal).placeholder_text("名称").text(self.draft.name.as_str()).on_text_changed(context.callback(msg_edit_name)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(1),
                                themed_text_box(&pal).placeholder_text("部位").text(self.draft.location.as_str()).on_text_changed(context.callback(msg_edit_location)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(2),
                                themed_text_box(&pal).placeholder_text("计算公式").text(self.draft.formula.as_str()).on_text_changed(context.callback(msg_edit_formula)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(3),
                                themed_text_box(&pal).placeholder_text("件数").text(self.draft.count_expr.as_str()).on_text_changed(context.callback(msg_edit_count)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(4),
                                ComboBox::new().items_source(UNIT_OPTIONS).selected_index(cur_unit_idx).horizontal_alignment(HorizontalAlignment::Stretch).vertical_alignment(VerticalAlignment::Center).on_selection_changed(context.callback(AppMsg::SelectUnitDropdown)).margin(Thickness::uniform(2.0)).grid_column(5),
                                lined_cell(6, &qty_s, qty_fg, HorizontalAlignment::Right, pal.grid_line, true),
                                themed_text_box(&pal).placeholder_text("代码").text(self.draft.var_name.as_str()).on_text_changed(context.callback(msg_edit_var_name)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(7),
                                Grid::new().grid_column(8).children((
                                    // 无来源（无测量ID且无墙段）纯文本淡灰—，不可点击
                                    if row.source_measurement_id.is_none() && row.seg.is_none() {
                                        <TextBlock as Into<View>>::into(TextBlock::new().text("—").foreground(Brush::Solid(pal.text_mut)).font_size(11.5).horizontal_alignment(HorizontalAlignment::Center).vertical_alignment(VerticalAlignment::Center))
                                    } else {
                                        <Button as Into<View>>::into(Button::new().resource_overrides(btn_feedback(&pal)).padding(Thickness::uniform(0.0)).horizontal_alignment(HorizontalAlignment::Stretch)
                                            .background(Brush::Solid(Color::transparent()))
                                            .content(btn_txt_small(&format!("↗{source_txt}"), pal.text_acc))
                                            .on_click(context.message(AppMsg::LocateRowSource(idx))))
                                    },
                                    Border::new().background(Brush::Solid(pal.grid_line)).width(1.0).horizontal_alignment(HorizontalAlignment::Right),
                                )),
                                Grid::new().grid_column(9).children((
                                    status_cell_view(row_status, row.locked, excl, &pal),
                                    Border::new().background(Brush::Solid(pal.grid_line)).width(1.0).horizontal_alignment(HorizontalAlignment::Right),
                                )),
                                themed_text_box(&pal).placeholder_text("备注").text(self.draft.note.as_str()).on_text_changed(context.callback(msg_edit_note)).vertical_alignment(VerticalAlignment::Center).margin(Thickness::uniform(2.0)).grid_column(10),
                            ));
                            let sel_h = row_h.max(38.0);
                            this_h = sel_h;
                            row_view = Grid::new().height(sel_h).min_height(sel_h).max_height(sel_h).children((Border::new().background(Brush::Solid(bg)), Border::new().background(Brush::Solid(pal.sel_bar)).width(3.0).horizontal_alignment(HorizontalAlignment::Left), eg.height(sel_h).min_height(sel_h).max_height(sel_h), Border::new().background(Brush::Solid(pal.grid_line)).height(1.0).vertical_alignment(VerticalAlignment::Bottom))).into();
                        } else {
                            let rg = Grid::new().columns(cols).width(table_total_w).horizontal_alignment(HorizontalAlignment::Left).children((
                                lined_cell(0, ev.tree_code.as_str(), pal.text_mut, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(1, row.name.as_str(), name_fg, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(2, row.location.as_str(), pal.text_mut, HorizontalAlignment::Left, pal.grid_line, true),
                                // beta.31 C2 公式列显示代入值；代号公式在 fx 栏/选中编辑框
                                lined_cell(3, formula_display.get(&idx).map(|s| s.as_str()).unwrap_or(row.formula.as_str()), if row.formula.contains('[') { pal.check_ok_text } else { name_fg }, HorizontalAlignment::Left, pal.grid_line, true),
                                lined_cell(4, row.count_expr.as_str(), pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(5, row.unit.as_str(), pal.text_mut, HorizontalAlignment::Center, pal.grid_line, true),
                                lined_cell(6, &qty_s, qty_fg, HorizontalAlignment::Right, pal.grid_line, true),
                                lined_cell(7, row.var_name.as_str(), if excl { pal.text_mut } else { pal.text_acc }, HorizontalAlignment::Center, pal.grid_line, true),
                                Grid::new().grid_column(8).children((
                                    // 无来源（无测量ID且无墙段）纯文本淡灰—，不可点击
                                    if row.source_measurement_id.is_none() && row.seg.is_none() {
                                        <TextBlock as Into<View>>::into(TextBlock::new().text("—").foreground(Brush::Solid(pal.text_mut)).font_size(11.5).horizontal_alignment(HorizontalAlignment::Center).vertical_alignment(VerticalAlignment::Center))
                                    } else {
                                        <Button as Into<View>>::into(Button::new().resource_overrides(btn_feedback(&pal)).padding(Thickness::uniform(0.0)).horizontal_alignment(HorizontalAlignment::Stretch)
                                            .background(Brush::Solid(Color::transparent()))
                                            .content(btn_txt_small(&format!("↗{source_txt}"), pal.text_acc))
                                            .on_click(context.message(AppMsg::LocateRowSource(idx))))
                                    },
                                    Border::new().background(Brush::Solid(pal.grid_line)).width(1.0).horizontal_alignment(HorizontalAlignment::Right),
                                )),
                                Grid::new().grid_column(9).children((
                                    Button::new().resource_overrides(btn_feedback(&pal)).padding(Thickness::uniform(0.0)).horizontal_alignment(HorizontalAlignment::Stretch)
                                        .background(Brush::Solid(Color::transparent()))
                                        .content(status_cell_view(row_status, row.locked, excl, &pal))
                                        .on_click(context.message(AppMsg::SetRowReviewStatus(idx,
                                            if row.review_status == ReviewStatus::Verified { ReviewStatus::Pending } else { ReviewStatus::Verified }))),
                                    Border::new().background(Brush::Solid(pal.grid_line)).width(1.0).horizontal_alignment(HorizontalAlignment::Right),
                                )),
                                lined_cell(10, &note_display, if row.manual_override && !excl { pal.warn } else { pal.text_mut }, HorizontalAlignment::Left, pal.grid_line, false),
                            ));
                            this_h = row_h;
                            row_view = instant_select_row(bg, false, pal.sel_bar, pal.grid_line, row_h, rg, context.message(AppMsg::SelectRow(idx))).into();
                        }
                    }
                    // beta.7 覆盖层：填充预览浅蓝 / 种子格工程蓝
                    // 边框 / 可填充列点击选格 / 右下角填充柄。
                    // 预览与边框不挡指针；点击覆盖层只盖可填充
                    // 列跨度（部位..单位 + 备注两段），编号/工程
                    // 量/引用/来源/状态仍走整行选行与内嵌按钮，
                    // 不破坏窗口拖拽/滚轮/列宽拖拽（表头覆盖层
                    // 独立）与来源/状态按钮。选中行有编辑框，不
                    // 盖点击层（在编辑框打字同步选中格，见
                    // begin_cell_edit），只叠边框与填充柄。
                    let mut layers: Vec<View> = vec![row_view];
                    if row.kind == RowKind::Item {
                        if let Some(pos) = fill_col_pos {
                            let cell_x = if pos == 0 {
                                0.0
                            } else {
                                table_bounds[(pos - 1) as usize]
                            };
                            let cell_w = table_widths[pos as usize];
                            if cell_w > 0.0 && fill_preview_rows.contains(&idx) {
                                layers.push(
                                    Border::new()
                                        .background(Brush::Solid(Color::argb(
                                            70,
                                            pal.sel_bar.r,
                                            pal.sel_bar.g,
                                            pal.sel_bar.b,
                                        )))
                                        .border_brush(Brush::Solid(pal.sel_border))
                                        .border_thickness(Thickness::uniform(1.0))
                                        .width(cell_w)
                                        .height(this_h)
                                        .horizontal_alignment(HorizontalAlignment::Left)
                                        .vertical_alignment(VerticalAlignment::Top)
                                        .margin(Thickness::new(cell_x, 0.0, 0.0, 0.0))
                                        .is_hit_test_visible(false)
                                        .into(),
                                );
                            }
                            if cell_w > 0.0 && fill_seed_set.contains(&idx) {
                                let is_handle_row = fill_handle_row == Some(idx);
                                layers.push(
                                    Border::new()
                                        .background(Brush::Solid(Color::transparent()))
                                        .border_brush(Brush::Solid(if is_handle_row {
                                            pal.sel_bar
                                        } else {
                                            pal.sel_border
                                        }))
                                        .border_thickness(Thickness::uniform(2.0))
                                        .width(cell_w)
                                        .height(this_h)
                                        .horizontal_alignment(HorizontalAlignment::Left)
                                        .vertical_alignment(VerticalAlignment::Top)
                                        .margin(Thickness::new(cell_x, 0.0, 0.0, 0.0))
                                        .is_hit_test_visible(false)
                                        .into(),
                                );
                            }
                        }
                        if !is_sel {
                            // 可填充列跨度 A：名称(1)..单位(5)（含部位2）
                            let span_a_x = table_bounds[0];
                            let span_a_w = table_bounds[5] - table_bounds[0];
                            if span_a_w > 0.0 {
                                let bounds = table_bounds;
                                layers.push(
                                    Border::new()
                                        .background(Brush::Solid(Color::transparent()))
                                        .width(span_a_w)
                                        .height(this_h)
                                        .horizontal_alignment(HorizontalAlignment::Left)
                                        .vertical_alignment(VerticalAlignment::Top)
                                        .margin(Thickness::new(span_a_x, 0.0, 0.0, 0.0))
                                        .on_pointer_pressed(context.callback(
                                            move |info: PointerEventInfo| {
                                                let ax = span_a_x + info.x;
                                                let pos = (1..=5u8)
                                                    .find(|&pp| ax < bounds[pp as usize])
                                                    .unwrap_or(5);
                                                AppMsg::SelectCell(
                                                    idx,
                                                    pos,
                                                    info.modifiers
                                                        .contains(InputModifiers::SHIFT),
                                                )
                                            },
                                        ))
                                        .into(),
                                );
                            }
                            // 可填充列跨度 B：备注(10)
                            let span_b_x = table_bounds[9];
                            let span_b_w = table_bounds[10] - table_bounds[9];
                            if span_b_w > 0.0 {
                                layers.push(
                                    Border::new()
                                        .background(Brush::Solid(Color::transparent()))
                                        .width(span_b_w)
                                        .height(this_h)
                                        .horizontal_alignment(HorizontalAlignment::Left)
                                        .vertical_alignment(VerticalAlignment::Top)
                                        .margin(Thickness::new(span_b_x, 0.0, 0.0, 0.0))
                                        .on_pointer_pressed(context.callback(
                                            move |info: PointerEventInfo| {
                                                AppMsg::SelectCell(
                                                    idx,
                                                    10,
                                                    info.modifiers
                                                        .contains(InputModifiers::SHIFT),
                                                )
                                            },
                                        ))
                                        .into(),
                                );
                            }
                        }
                        // 填充柄：末种子行选中格右下角小方块（14px
                        // 命中区、8px 工程蓝方块，十字光标）；按下
                        // 捕获指针拖拽预览，松手写入，捕获丢失取消
                        if fill_handle_row == Some(idx) {
                            if let Some(pos) = fill_col_pos {
                                if table_widths[pos as usize] > 0.0 {
                                    layers.push(
                                        Border::new()
                                            .background(Brush::Solid(Color::transparent()))
                                            .width(14.0)
                                            .height(14.0)
                                            .horizontal_alignment(HorizontalAlignment::Left)
                                            .vertical_alignment(VerticalAlignment::Top)
                                            .margin(Thickness::new(
                                                (table_bounds[pos as usize] - 14.0).max(0.0),
                                                (this_h - 14.0).max(0.0),
                                                0.0,
                                                0.0,
                                            ))
                                            .capture_pointer_on_press(true)
                                            .pointer_cursor(InputSystemCursorShape::Cross)
                                            .content(
                                                Border::new()
                                                    .background(Brush::Solid(pal.sel_bar))
                                                    .border_brush(Brush::Solid(pal.surface_bg))
                                                    .border_thickness(Thickness::uniform(1.0))
                                                    .width(8.0)
                                                    .height(8.0)
                                                    .horizontal_alignment(
                                                        HorizontalAlignment::Right,
                                                    )
                                                    .vertical_alignment(
                                                        VerticalAlignment::Bottom,
                                                    ),
                                            )
                                            .on_pointer_pressed(context.callback(
                                                |info: PointerEventInfo| {
                                                    AppMsg::FillDragStart(info.window_y)
                                                },
                                            ))
                                            .on_pointer_moved(context.callback(msg_fill_moved))
                                            .on_pointer_released(context.callback(
                                                |info: PointerEventInfo| {
                                                    AppMsg::FillDragReleased(info.window_y)
                                                },
                                            ))
                                            .into(),
                                    );
                                }
                            }
                        }
                    }
                    row_views.push(
                        Grid::new()
                            .width(table_total_w)
                            .horizontal_alignment(HorizontalAlignment::Left)
                            .height(this_h)
                            .min_height(this_h)
                            .max_height(this_h)
                            .children(layers)
                            .into(),
                    );
                }

                let table_pager: View = if table_pages > 1 {
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0)
                        .horizontal_alignment(HorizontalAlignment::Center).grid_row(1).children((
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg))
                                .content(btn_txt_small("◀ 上一页", pal.text_pri))
                                .on_click(context.message(AppMsg::TablePageDelta(-1))),
                            TextBlock::new().text(format!(
                                "第 {}/{} 页 · 显示 {}-{} / 共 {} 行（窗口化构建，拖拽不卡）",
                                table_page + 1, table_pages,
                                if table_total == 0 { 0 } else { page_start + 1 }, page_end, table_total))
                                .foreground(fg_mut.clone()).font_size(11.5)
                                .vertical_alignment(VerticalAlignment::Center),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg))
                                .content(btn_txt_small("下一页 ▶", pal.text_pri))
                                .on_click(context.message(AppMsg::TablePageDelta(1))),
                        )).into()
                } else { Grid::new().grid_row(1).into() };
                let table_body = Grid::new().grid_row(4)
                    .rows([GridLength::Star(1.0), GridLength::Auto]).children((
                    Border::new().background(Brush::Solid(pal.surface_bg)).border_brush(Brush::Solid(pal.border)).border_thickness(Thickness::uniform(1.0)).grid_row(0),
                    ScrollViewer::new().grid_row(0).content(StackPanel::new().spacing(0.0).children(row_views)),
                    table_pager,
                ));

                // beta.22 公式编辑只留 fx 栏+表格内，底部大框移除
                // （高度还给表格，也消除撤销后标题/备注残留）
                let key_sender = context.sender();
                let calc_view: View = Border::new()
                    .on_key_up(RoutedCallback::new(move |info: KeyEventInfo| {
                        if info.key == VirtualKey::ESCAPE {
                            // beta.7 Esc 取消填充拖拽预览（未写入）；
                            // 未拖拽时清除单元格选中
                            let _ = key_sender.send(AppMsg::FillDragCancel);
                            true
                        } else if info.key == VirtualKey::ENTER {
                            key_sender.send(AppMsg::TableKeyNav(true));
                            true
                        } else if info.key == VirtualKey::TAB {
                            key_sender.send(AppMsg::TableKeyNav(false));
                            true
                        } else {
                            false
                        }
                    }))
                    .content(
                        Grid::new()
                            .rows([
                                GridLength::Auto,
                                GridLength::Auto,
                                GridLength::Auto,
                                GridLength::Auto,
                                GridLength::Star(1.0),
                            ])
                            .row_spacing(4.0)
                            .children((
                                table_cmd_bar,
                                fx_bar,
                                check_panel,
                                list_header,
                                table_body,
                            )),
                    )
                    .into();
                Grid::new().children((calc_view,))
            }

            WorkspaceTab::Summary => {
                // 汇总 + 导出 + 检查结果页
                let mut unit_totals: BTreeMap<(String, String, String), f64> = BTreeMap::new();
                let (mut n_pending, mut n_verified, mut n_manual, mut n_error, mut n_formula, mut n_locked, mut n_items, mut n_excluded) =
                    (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
                for (row, ev) in self.doc.rows.iter().zip(evals.iter()) {
                    if row.kind != RowKind::Item { continue; }
                    n_items += 1;
                    if row.exclude_from_total { n_excluded += 1; }
                    if row.locked { n_locked += 1; }
                    match row.effective_review_status(ev.subtotal.is_err()) {
                        ReviewStatus::Pending => n_pending += 1,
                        ReviewStatus::Verified => n_verified += 1,
                        ReviewStatus::ManualOverride => n_manual += 1,
                        ReviewStatus::Error => n_error += 1,
                        ReviewStatus::FormulaOnly => n_formula += 1,
                    }
                    // beta.7 汇总页手工聚合与 core/导出统一口径：
                    // 不计行、汇总子行均不进合计
                    if gcsp_core::counts_toward_total(row) {
                        if let Ok(v) = ev.subtotal {
                            let u = if row.unit.trim().is_empty() { "无单位".into() } else { row.unit.trim().to_string() };
                            *unit_totals.entry((row.item_code.trim().to_string(), row.name.clone(), u)).or_insert(0.0) += v;
                        }
                    }
                }
                let mut summary_items: Vec<View> = vec![
                    TextBlock::new().text(format!("工程汇总 · {}", self.doc.project_name)).foreground(fg_pri.clone()).font_size(16.0).into(),
                    TextBlock::new().text(format!("明细 {n_items} 项：待核对 {n_pending} · 已核对 {n_verified} · 手动覆盖 {n_manual} · 错误 {n_error} · 仅公式可推导 {n_formula} · 已锁定 {n_locked} · 不计 {n_excluded}"))
                        .foreground(fg_mut.clone()).font_size(12.5).text_wrapping(TextWrapping::Wrap).into(),
                    TextBlock::new().text(format!("图纸 {} 张 · 量测来源 {} 条 · 映射模板 {} 条 · 自定义模板 {} 个 · 工程参数 {} 个",
                        self.doc.drawings.len(), self.doc.measurements.len(), self.doc.mappings.len(), self.doc.custom_templates.len(), self.doc.parameters.len()))
                        .foreground(fg_mut.clone()).font_size(12.5).into(),
                ];
                if unit_totals.is_empty() {
                    summary_items.push(TextBlock::new().text("暂无可汇总工程量").foreground(fg_mut.clone()).font_size(12.5).into());
                }
                for ((code, name, u), v) in &unit_totals {
                    summary_items.push(TextBlock::new().text(if code.is_empty() {
                        format!("{name}：{} {u}", fmt_qty(*v, d))
                    } else {
                        format!("{code} {name}：{} {u}", fmt_qty(*v, d))
                    }).foreground(fg_acc.clone()).font_size(14.0).into());
                }
                // beta.6 待指认明示（Hardy 评审 2）：汇总含
                // 待指认量必须显眼警告，与导出同口径文案
                if let Some(warn) = gcsp_core::unassigned_material_warning(
                    &gcsp_core::unassigned_material_totals_with_evals(&self.doc, evals),
                ) {
                    summary_items.push(TextBlock::new().text(warn)
                        .foreground(Brush::Solid(pal.warn)).font_size(13.0)
                        .text_wrapping(TextWrapping::Wrap).into());
                }
                for drw in &self.doc.drawings {
                    summary_items.push(TextBlock::new().text(format!("图 [{}] {}", drw.id, drw.meta_label()))
                        .foreground(fg_mut.clone()).font_size(11.5).into());
                }

                // 分组汇总：读 recalc_cache 缓存（已按楼层→专业→清单项排序），
                // view 不再每帧重算；分页只构建当前页 60 行 View，
                // 减少整树重建节点（ListView 为 eager 构建、ItemsRepeater
                // 需独立滚动视口与本页卡片结构冲突，故分页，见常量注释）。
                let entries = &self.cached_summary_entries;
                let total_entries = entries.len();
                let page_count = total_entries.div_ceil(SUMMARY_PAGE_SIZE).max(1);
                let page = self.summary_page.min(page_count - 1);
                let page_start = page * SUMMARY_PAGE_SIZE;
                let page_end = (page_start + SUMMARY_PAGE_SIZE).min(total_entries);
                let page_entries = &entries[page_start..page_end];
                let pager = |pal: &ThemePalette| -> View {
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(6.0)
                        .children((
                            Button::new().resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(pal.btn_bg))
                                .is_enabled(page > 0)
                                .content(btn_txt_small("上一页", pal.text_pri))
                                .on_click(context.message(AppMsg::SummaryPageDelta(-1))),
                            TextBlock::new()
                                .text(format!(
                                    "第 {}/{} 页 · 共 {} 个清单项 · 本页 {}–{}",
                                    page + 1,
                                    page_count,
                                    total_entries,
                                    if total_entries == 0 { 0 } else { page_start + 1 },
                                    page_end
                                ))
                                .foreground(fg_mut.clone())
                                .font_size(11.5)
                                .vertical_alignment(VerticalAlignment::Center),
                            Button::new().resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(pal.btn_bg))
                                .is_enabled(page + 1 < page_count)
                                .content(btn_txt_small("下一页", pal.text_pri))
                                .on_click(context.message(AppMsg::SummaryPageDelta(1))),
                        ))
                        .into()
                };
                let spec_of = |e: &gcsp_core::SummaryEntry| {
                    e.row_indices
                        .first()
                        .and_then(|&i| self.doc.rows.get(i))
                        .map(|r| r.specialty)
                };
                let mut group_items: Vec<View> = vec![
                    TextBlock::new()
                        .text("分组汇总（楼层 / 专业 / 清单项）· 点「定位计算行/定位图纸」跳转")
                        .foreground(fg_pri.clone())
                        .font_size(14.0)
                        .into(),
                ];
                if entries.is_empty() {
                    group_items.push(
                        TextBlock::new()
                            .text("暂无可分组汇总的工程量")
                            .foreground(fg_mut.clone())
                            .font_size(12.5)
                            .into(),
                    );
                } else {
                    group_items.push(pager(&pal));
                }
                let mut last_floor = String::new();
                let mut last_spec = String::new();
                for entry in page_entries {
                    if entry.floor != last_floor {
                        last_floor = entry.floor.clone();
                        last_spec.clear();
                        group_items.push(
                            TextBlock::new()
                                .text(format!("【{}】", entry.floor))
                                .foreground(fg_acc.clone())
                                .font_size(13.0)
                                .into(),
                        );
                    }
                    let spec_label = spec_of(entry)
                        .map(|sp| sp.label())
                        .unwrap_or("未分类");
                    if spec_label != last_spec {
                        last_spec = spec_label.to_string();
                        group_items.push(
                            TextBlock::new()
                                .text(format!("  {spec_label}"))
                                .foreground(fg_pri.clone())
                                .font_size(12.5)
                                .into(),
                        );
                    }
                    let first_idx = entry.row_indices.first().copied();
                    let src_idx = entry.row_indices.iter().copied().find(|&i| {
                        self.doc
                            .rows
                            .get(i)
                            .map(|r| r.source_measurement_id.is_some())
                            .unwrap_or(false)
                    });
                    let locate_btn: View = match first_idx {
                        Some(fi) => Button::new().resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(pal.btn_bg))
                            .content(btn_txt_small("定位计算行", pal.text_acc))
                            .on_click(context.message(AppMsg::LocateSummaryRow(fi)))
                            .grid_column(2)
                            .into(),
                        None => TextBlock::new()
                            .text("⚠ 公式错误")
                            .foreground(Brush::Solid(pal.warn))
                            .font_size(11.0)
                            .vertical_alignment(VerticalAlignment::Center)
                            .grid_column(2)
                            .into(),
                    };
                    let drawing_btn: View = match src_idx {
                        Some(si) => Button::new().resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(pal.btn_bg))
                            .content(btn_txt_small("定位图纸", pal.text_acc))
                            .on_click(context.message(AppMsg::LocateSummaryDrawing(si)))
                            .grid_column(3)
                            .into(),
                        None => TextBlock::new()
                            .text("无图纸来源")
                            .foreground(fg_mut.clone())
                            .font_size(11.0)
                            .vertical_alignment(VerticalAlignment::Center)
                            .grid_column(3)
                            .into(),
                    };
                    let code_prefix = if entry.item_code.trim().is_empty() {
                        String::new()
                    } else {
                        format!("{} ", entry.item_code.trim())
                    };
                    let err_suffix = if entry.error_row_count > 0 {
                        format!("，{} 行错误未计入", entry.error_row_count)
                    } else {
                        String::new()
                    };
                    group_items.push(
                        Grid::new()
                            .columns([
                                GridLength::Star(1.0),
                                GridLength::Pixel(150.0),
                                GridLength::Pixel(96.0),
                                GridLength::Pixel(96.0),
                            ])
                            .column_spacing(6.0)
                            .children((
                                TextBlock::new()
                                    .text(format!(
                                        "    {code_prefix}{}（{} 行{err_suffix}）",
                                        entry.item_name, entry.row_count
                                    ))
                                    .foreground(fg_pri.clone())
                                    .font_size(12.0)
                                    .text_wrapping(TextWrapping::NoWrap)
                                    .text_trimming(TextTrimming::CharacterEllipsis)
                                    .max_lines(1)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(0),
                                TextBlock::new()
                                    .text(format!(
                                        "{} {}",
                                        fmt_qty(entry.quantity, d),
                                        entry.unit
                                    ))
                                    .foreground(Brush::Solid(pal.text_qty))
                                    .font_size(12.0)
                                    .horizontal_alignment(HorizontalAlignment::Right)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(1),
                                locate_btn,
                                drawing_btn,
                            ))
                            .into(),
                    );
                }
                if page_count > 1 {
                    group_items.push(pager(&pal));
                }

                let errs = self.check_issues.iter().filter(|i| i.is_error()).count();
                let warns = self.check_issues.len() - errs;
                let mut check_items: Vec<View> = vec![
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                        TextBlock::new().text(if self.check_issues.is_empty() {
                            "检查结果：未发现问题 ✓".into()
                        } else {
                            format!("检查结果：{errs} 个错误、{warns} 个警告")
                        }).foreground(if errs > 0 { Brush::Solid(pal.warn) } else { fg_acc.clone() })
                            .font_size(13.0).vertical_alignment(VerticalAlignment::Center),
                        Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("重新检查", pal.sel_text))
                            .on_click(context.message(AppMsg::RunFormulaCheck)),
                    )).into(),
                ];
                for (ii, issue) in self.check_issues.iter().take(100).enumerate() {
                    let row_txt = issue.row_index.map(|r| format!("第{}行 ", r + 1)).unwrap_or_default();
                    check_items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                        TextBlock::new().text(format!("[{}·{}] {row_txt}{}", issue.severity.label(), issue.kind.label(), issue.message))
                            .foreground(if issue.is_error() { Brush::Solid(pal.warn) } else { fg_pri.clone() })
                            .font_size(11.5).text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center),
                        Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("定位", pal.text_acc))
                            .on_click(context.message(AppMsg::LocateIssue(ii))),
                    )).into());
                }
                if self.check_issues.len() > 100 {
                    check_items.push(TextBlock::new().text(format!("（共 {} 条，只显示前 100 条）", self.check_issues.len()))
                        .foreground(fg_mut.clone()).font_size(11.0).into());
                }
                if !self.diff_report.is_empty() {
                    check_items.push(TextBlock::new()
                        .text(format!("重导差异：{} 条变化，{} 条因人工覆盖/锁定待确认（图纸页右侧可确认应用）", self.diff_report.len(), self.diff_held.len()))
                        .foreground(Brush::Solid(pal.warn)).font_size(12.0).text_wrapping(TextWrapping::Wrap).into());
                }

                round_stretch(pal.surface_bg, pal.border, Thickness::uniform(12.0), 8.0,
                    Grid::new().children((ScrollViewer::new().content(StackPanel::new().spacing(10.0).children((
                        round_card(pal.toolbar_bg, pal.border, Thickness::uniform(12.0), 8.0,
                            StackPanel::new().spacing(5.0).children(summary_items)),
                        round_card(pal.toolbar_bg, pal.border, Thickness::uniform(12.0), 8.0,
                            StackPanel::new().spacing(4.0).children(group_items)),
                        round_card(pal.toolbar_bg, pal.border, Thickness::uniform(12.0), 8.0,
                            StackPanel::new().spacing(6.0).children((
                                TextBlock::new().text("导出").foreground(fg_pri.clone()).font_size(14.0),
                                StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                                    Button::new().resource_overrides(btn_feedback_cta(&pal)).background(Brush::Solid(pal.cta_bg)).padding(Thickness::new(14.0, 8.0, 14.0, 8.0))
                                        .content(btn_txt_bold("导出 Excel 计算书", pal.cta_text)).on_click(context.message(AppMsg::PickExportXlsx(false))),
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(14.0, 8.0, 14.0, 8.0))
                                        .content(btn_txt("导出 PDF 计算书", pal.text_pri)).on_click(context.message(AppMsg::PickExportPdf(false))),
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(14.0, 8.0, 14.0, 8.0))
                                        .content(btn_txt("导出诊断包", pal.text_pri)).on_click(context.message(AppMsg::ExportDiagnostics)),
                                    Button::new().resource_overrides(if self.is_dirty { btn_feedback_cta(&pal) } else { if self.is_dirty { btn_feedback_sel(&pal) } else { btn_feedback(&pal) } }).background(Brush::Solid(if self.is_dirty { pal.cta_bg } else { pal.btn_bg })).padding(Thickness::new(14.0, 8.0, 14.0, 8.0))
                                        .content(if self.is_dirty { btn_txt_bold("保存工程 *", pal.cta_text) } else { btn_txt("保存工程", pal.text_pri) }).on_click(context.message(AppMsg::SaveProject)),
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(14.0, 8.0, 14.0, 8.0))
                                        .content(btn_txt("另存为 .gcsp", pal.text_pri)).on_click(context.message(AppMsg::PickSaveProject)),
                                )),
                                TextBlock::new().text("导出前建议先处理上方检查错误与待核对项；.gcsp 内含图纸、量测来源、映射与自定义模板。")
                                    .foreground(fg_mut.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap),
                            ))),
                        round_card(pal.toolbar_bg, pal.border, Thickness::uniform(12.0), 8.0,
                            StackPanel::new().spacing(4.0).children(check_items)),
                    ))),)))
            }

            WorkspaceTab::Cad => {
                if let Some(ref cad) = self.cad_doc {
                    let scale = self.cad_scale_len();
                    let dg = &cad.diagnostics;
                    let hl_tip = self.cad_highlight_layer.as_deref().map(|l| format!("  |  高亮图层: [{l}]")).unwrap_or_default();
                    let sel_tip = self.cad_selected_region.as_ref()
                        .and_then(|(l, i)| region_global_number(cad, l, *i))
                        .map(|n| format!("  |  已选闭合环 #{n}")).unwrap_or_default();
                    // 悬停环号（与画布徽章悬停高亮对应，点击即选中该环）
                    let hover_tip = self.cad_hover_region.as_ref()
                        .map(|(_, _, n)| format!("  |  悬停闭合环 #{n}（点击选中）"))
                        .unwrap_or_default();
                    // 评审顺序4 导入诊断：默认收起为步骤条上的「⚠ N项」
                    // chip，点击展开警告全文+来源/诊断统计（信息不丢）
                    let diag_warn = cad_import_warning(cad);
                    let diag_count = cad_import_warning_count(cad)
                        .max(usize::from(diag_warn.is_some()));
                    let diag_banner: View = if self.diag_expanded {
                        // v1.2.0 P0-4 可读三类列表，限高240滚动
                        let mut items: Vec<View> = Vec::new();
                        let proxy_total = dg.proxy_entity_count + dg.proxy_object_count;
                        items.push(TextBlock::new().text("① 天正代理对象").foreground(fg_acc.clone()).font_size(12.5).into());
                        if proxy_total>0 || dg.proxy_warning.is_some() {
                            items.push(TextBlock::new().text(format!("代理实体 {} 个、代理对象 {} 个，已提取 {} 条，丢失类型：{}", dg.proxy_entity_count, dg.proxy_object_count, dg.proxy_extracted_count, if dg.proxy_lost_types.is_empty(){"无".to_string()}else{dg.proxy_lost_types.join("、")})).foreground(fg_pri.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                            items.push(TextBlock::new().text("处理：在天正/AutoCAD 执行 LCZH 导出 T3/DXF 后重新导入再核对。").foreground(Brush::Solid(pal.warn)).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                        } else { items.push(TextBlock::new().text("无").foreground(fg_mut.clone()).font_size(11.5).into()); }
                        items.push(Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small(&format!("{} ② 不支持实体（{} 个，自定义类 {} 类）", if self.diag_unsupported_open{"▾"}else{"▸"}, dg.unsupported_count, dg.custom_classes.len()), pal.text_pri)).on_click(context.message(AppMsg::ToggleDiagUnsupported)).into());
                        if self.diag_unsupported_open {
                            if dg.custom_classes.is_empty() { items.push(TextBlock::new().text("无自定义类").foreground(fg_mut.clone()).font_size(11.5).into()); }
                            for c in dg.custom_classes.iter().take(60) {
                                items.push(TextBlock::new().text(format!("· {}{}", c.record_name, if c.is_tangent_like{"（疑似天正）"}else{""})).foreground(fg_mut.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap).into());
                            }
                        }
                        items.push(TextBlock::new().text("③ 单位·尺度·层高提醒").foreground(fg_acc.clone()).font_size(12.5).into());
                        items.push(TextBlock::new().text(format!("单位 {}（来源 {}，scale={}）{}；原始实体 {} 几何线 {} 闭合环 {} 图块 {} 文字 {} 忽略辅助层 {}", cad.unit_label, cad.unit_source.label(), cad.scale, if cad.unit_source==gcsp_cad::UnitSource::Inferred{" ⚠推断待确认"}else{""}, cad.raw_entity_count, dg.geometry_count, dg.closed_count, dg.block_count, dg.text_count, dg.ignored_layer_count)).foreground(fg_pri.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                        for w in scale_sanity_warnings(cad) { items.push(TextBlock::new().text(format!("⚠ {w}")).foreground(Brush::Solid(pal.warn)).font_size(11.5).text_wrapping(TextWrapping::Wrap).into()); }
                        if let Some(w)=&diag_warn { items.push(TextBlock::new().text(w.as_str()).foreground(fg_mut.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap).into()); }
                        items.push(Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt_small("导出诊断", pal.sel_text)).on_click(context.message(AppMsg::ExportDiagnostics)).into());
                        round_card(pal.grp1_bg, pal.warn, Thickness::new(10.0,7.0,10.0,7.0), 8.0,
                            ScrollViewer::new().max_height(240.0).content(StackPanel::new().spacing(3.0).children(items))).into()
                    } else { <Grid as Into<View>>::into(Grid::new()) };
                    // beta.30 B6/B7 步骤条真打勾（删 eff_done 补勾）+
                    // chip 可点选步；只显示当前步工具一行（见 cad_toolbar）
                    let (step_done, disp_step, missing_h) = {
                        let active_id = self.active_drawing_id();
                        let param_ok = |n: &str| {
                            self.doc.parameter_value(n)
                                .is_some_and(|v| v.is_finite() && v > 0.0)
                        };
                        // B5/B6 层高按每个平面幅检查（类别走缓存）
                        let mut plan_total = 0usize;
                        let mut plan_missing = 0usize;
                        for (i, sc) in self.sheet_scopes.iter().enumerate() {
                            if self.sheet_kinds_cache.get(i) == Some(&SheetKind::Plan) {
                                plan_total += 1;
                                if !sc.storey_height_m.is_some_and(|v| v > 0.0) {
                                    plan_missing += 1;
                                }
                            }
                        }
                        let height_ok = if plan_total > 0 {
                            plan_missing == 0
                        } else if !self.sheet_scopes.is_empty() {
                            self.active_scope
                                .and_then(|i| self.sheet_scopes.get(i))
                                .and_then(|sc| sc.storey_height_m)
                                .is_some_and(|v| v > 0.0)
                        } else {
                            self.whole_storey_confirmed()
                        };
                        let step_done = [
                            !self.sheet_scopes.is_empty(),
                            self.doc.layer_assignments.iter().any(|a| a.confirmed)
                                || self.layer_assignments.iter().any(|a| a.confirmed),
                            height_ok && param_ok("墙厚"),
                            self.geo_scanned_for.as_deref() == Some(active_id.as_str())
                                || self.rebar_scanned_for.as_deref() == Some(active_id.as_str()),
                            self.doc.rows.iter().any(|r| r.note.contains("[自动算量]")),
                        ];
                        let cur_step = step_done.iter().position(|d| !*d).unwrap_or(4);
                        let disp = self.cad_step_override.unwrap_or(cur_step).min(4);
                        (step_done, disp, plan_missing)
                    };
                    let step_bar: View = {
                        let mut chips: Vec<View> = Vec::new();
                        for (i, label) in ["①框分幅", "②指认图层", "③填层高墙厚", "④识别核对", "⑤自动算量"]
                            .iter().enumerate()
                        {
                            // 第3批：步骤纵排左栏，不再用横向分隔符
                            // beta.34 前面步骤改动后后面标需重新生成
                            let stale = self.cad_stale_from.is_some_and(|f| i >= f)
                                && step_done[4];
                            let badge = if stale {
                                " 需重新生成".to_string()
                            } else if i == 2 && missing_h > 0 {
                                format!(" ⚠{missing_h}")
                            } else { String::new() };
                            chips.push(Button::new().resource_overrides(if i == disp_step { btn_feedback_sel(&pal) } else { btn_feedback(&pal) })
                                .background(Brush::Solid(if i == disp_step { pal.sel_bg } else { pal.btn_bg }))
                                .content(btn_txt(&format!("{}{label}{badge}", if step_done[i] && !stale { "✓ " } else { "" }),
                                    if stale || (i == 2 && missing_h > 0) { pal.warn } else if i == disp_step { pal.sel_text } else if step_done[i] { pal.text_pri } else { pal.text_mut }))
                                .on_click(context.message(AppMsg::SetCadStep(i)))
                                .into());
                        }
                        chips.push(Button::new().resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(pal.btn_bg))
                            .content(btn_txt(&if diag_count > 0 {
                                format!("⚠ {}项{}", diag_count, if self.diag_expanded { "▴" } else { "▾" })
                            } else {
                                format!("诊断✓{}", if self.diag_expanded { "▴" } else { "▾" })
                            }, if diag_count > 0 { pal.warn } else { pal.text_mut }))
                            .on_click(context.message(AppMsg::ToggleDiagBanner)).into());
                        chips.push(Button::new().resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(if self.cad_help_expanded { pal.btn_active_bg } else { pal.btn_bg }))
                            .content(btn_txt("说明", if self.cad_help_expanded { pal.sel_text } else { pal.text_pri }))
                            .on_click(context.message(AppMsg::ToggleCadHelp)).into());
                        if !sel_tip.is_empty() || !hover_tip.is_empty() {
                            chips.push(TextBlock::new().text(format!("{sel_tip}{hover_tip}"))
                                .foreground(fg_mut.clone()).font_size(11.5)
                                .vertical_alignment(VerticalAlignment::Center).into());
                        }
                        StackPanel::new().spacing(5.0).children(chips).into()
                    };
                    // 操作说明默认收起（点步骤条「说明」展开），省画布高度
                    let help_view: View = if self.cad_help_expanded {
                        TextBlock::new().text("着色：墙橙红 / 柱品红 / 梁蓝 / 门窗绿，编号徽章同色；编号徽章固定小尺寸偏环右上角，默认只显示选中/悬停（其余抽稀小点），鼠标移开即消失，Esc 清除选中；点「编号徽章:选中/悬停」可切全部显示（全部时常显）；筛选按钮数字为构件数（墙/门窗等识别候选数），只看某类时其余降到35%亮度不隐藏、柱实心加粗；复核着色开时未被认领的墙线标红。分幅：自动分幅按图框切分多层平面，或用分幅框选工具拖拽框选，选定后识别/算量只算该幅。操作：滚轮以光标为中心缩放、中键拖拽平移、中键双击/F 适应、左键点击徽章选中闭合环；光标停在画布上即可用快捷键 +/- 缩放、0 复位、方向键平移、Esc 取消工具。").foreground(fg_mut.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).into()
                    } else {
                        Grid::new().into()
                    };
                    // beta.30 B7 工具区重排：步骤条一行 + 当前步工具
                    // 一行（删放大/缩小/四方向按钮，滚轮/键盘缩放平移）；
                    // 条件行（扫描/校准/诊断/说明）按需出现不算工具行；
                    // 步骤③层高表格多行卡为例外（B5）。
                    let step_tools: View = {
                        let mut btns: Vec<View> = Vec::new();
                        // 三档规范：普通/选中激活浅蓝/主 CTA 描边浅蓝
                        // 加粗（不恢复深蓝满色白字，v1.2.1 实测看不清）
                        let push_btn = |btns: &mut Vec<View>, label: String, active: bool, msg: AppMsg| {
                            btns.push(Button::new().resource_overrides(if active { btn_feedback_sel(&pal) } else { btn_feedback(&pal) })
                                .background(Brush::Solid(if active { pal.sel_bg } else { pal.btn_bg }))
                                .content(btn_txt(&label, if active { pal.sel_text } else { pal.text_pri }))
                                .on_click(context.message(msg)).into());
                        };
                        let push_cta = |btns: &mut Vec<View>, label: String, msg: AppMsg| {
                            btns.push(Button::new().resource_overrides(btn_feedback_cta(&pal))
                                .background(Brush::Solid(pal.cta_bg))
                                .content(btn_txt_bold(&label, pal.cta_text))
                                .on_click(context.message(msg)).into());
                        };
                        match disp_step {
                            0 => {
                                push_btn(&mut btns, "自动分幅".into(), true, AppMsg::DetectSheetScopes);
                                push_btn(&mut btns, "分幅框选".into(), self.cad_tool == CadTool::ScopeSelect, AppMsg::SetCadTool(CadTool::ScopeSelect));
                                if self.active_scope.and_then(|i| self.sheet_scopes.get(i)).is_some_and(|sc| sc.source == SheetScopeSource::Manual) {
                                    push_btn(&mut btns, "删除当前框选图幅".into(), false, AppMsg::DeleteActiveScope);
                                }
                                push_btn(&mut btns, format!("框选忽略({})", self.ignore_zones.len()), self.cad_tool == CadTool::IgnoreZone, AppMsg::SetCadTool(CadTool::IgnoreZone));
                                if !self.ignore_zones.is_empty() {
                                    push_btn(&mut btns, "清除忽略区".into(), false, AppMsg::ClearIgnoreZones);
                                }
                                push_btn(&mut btns, "整图".into(), self.active_scope.is_none(), AppMsg::SelectSheetScope(None));
                                for (i, sc) in self.sheet_scopes.iter().enumerate() {
                                    push_btn(&mut btns, format!("{}{}", sc.name,
                                        if sc.floor.is_empty() { String::new() } else { format!("({})", sc.floor) }),
                                        self.active_scope == Some(i), AppMsg::SelectSheetScope(Some(i)));
                                }
                                push_btn(&mut btns, "适应".into(), false, AppMsg::CadFitAdapt);
                                push_btn(&mut btns, "全图".into(), false, AppMsg::CadShowFullBounds);
                                push_btn(&mut btns, if self.cad_canvas_w > 0.0 { format!("画布≤{}px", self.cad_canvas_w as i32) } else { "画布填满".into() }, false, AppMsg::CadCycleCanvasSize);
                                push_btn(&mut btns, "批量导入".into(), false, AppMsg::PickImportCadBatch);
                                push_btn(&mut btns, if narrow { "重新导入".into() } else { "重新导入(差异对比)".into() }, false, AppMsg::PickReimportCad);
                                btns.push(TextBlock::new().text(format!("单位:{}{}", cad.unit_label,
                                    if cad.unit_source == gcsp_cad::UnitSource::Inferred { "⚠推断" } else { "" }))
                                    .foreground(if cad.unit_source == gcsp_cad::UnitSource::Inferred { Brush::Solid(pal.warn) } else { fg_mut.clone() })
                                    .font_size(11.5).vertical_alignment(VerticalAlignment::Center).into());
                                for unit in DrawingUnit::all() {
                                    let active = (cad.scale - unit.scale_to_m()).abs() < 1e-12;
                                    push_btn(&mut btns, unit.label().into(), active, AppMsg::SetCadUnit(unit));
                                }
                            }
                            1 => {
                                push_btn(&mut btns, "图层指认".into(), true, AppMsg::OpenLayerAssign);
                                btns.push(TextBlock::new().text("筛选:").foreground(fg_mut.clone()).font_size(11.5).vertical_alignment(VerticalAlignment::Center).into());
                                push_btn(&mut btns, "全部".into(), self.cad_category_filter.is_none(), AppMsg::SetCadCategoryFilter(None));
                                for cat in [ComponentCategory::Wall, ComponentCategory::ConcreteWall, ComponentCategory::Column, ComponentCategory::Beam, ComponentCategory::DoorWindow, ComponentCategory::Axis, ComponentCategory::Annotation] {
                                    // beta.34 筛选显示构件数（如墙147/门窗83），非线条数
                                    let n = self.cad_category_component_count(cat);
                                    let short = match cat {
                                        ComponentCategory::Wall => "墙",
                                        ComponentCategory::ConcreteWall => "混凝土墙",
                                        ComponentCategory::Column => "柱",
                                        ComponentCategory::Beam => "梁",
                                        ComponentCategory::DoorWindow => "门窗",
                                        ComponentCategory::Axis => "轴线",
                                        ComponentCategory::Annotation => "标注",
                                        ComponentCategory::Other => "其他",
                                    };
                                    push_btn(&mut btns, format!("{short}{n}"),
                                        self.cad_category_filter == Some(cat), AppMsg::SetCadCategoryFilter(Some(cat)));
                                }
                                push_btn(&mut btns, if self.review_coloring { "复核:开".into() } else { "复核:关".into() },
                                    self.review_coloring, AppMsg::ToggleReviewColoring);
                                push_btn(&mut btns, if self.show_all_marker_badges { "徽章:全部".into() } else { "徽章:选中".into() },
                                    self.show_all_marker_badges, AppMsg::ToggleMarkerBadges);
                                push_btn(&mut btns, if narrow { "清高亮".into() } else { "清除高亮".into() }, false, AppMsg::ClearCadHighlight);
                            }
                            2 => {
                                btns.push(TextBlock::new().text("逐幅核对楼层/层高/层数，缺项标红；点行选幅后编辑")
                                    .foreground(fg_mut.clone()).font_size(11.5).vertical_alignment(VerticalAlignment::Center).into());
                                if !self.sheet_scopes.is_empty() {
                                    push_btn(&mut btns, "计算全部平面图幅".into(), true, AppMsg::GenerateAllPlanScopes);
                                }
                            }
                            3 => {
                                push_btn(&mut btns, "几何识别".into(), true, AppMsg::ScanGeometry);
                                push_btn(&mut btns, if narrow { "平法识别".into() } else { "钢筋平法识别".into() }, true, AppMsg::ScanRebarAnnotations);
                                push_btn(&mut btns, if narrow { "OCR".into() } else { "OCR识别文字".into() }, false, AppMsg::RunOcr);
                                push_btn(&mut btns, "适应".into(), false, AppMsg::CadFitAdapt);
                                push_btn(&mut btns, "全图".into(), false, AppMsg::CadShowFullBounds);
                                for tool in [CadTool::Pick, CadTool::MeasureLength, CadTool::MeasureArea, CadTool::MeasurePolygon, CadTool::BlockExclude] {
                                    push_btn(&mut btns, tool.label().into(), self.cad_tool == tool, AppMsg::SetCadTool(tool));
                                }
                                push_btn(&mut btns, "两点校准".into(), self.calib_active, AppMsg::ToggleCalib);
                                if self.cad_tool == CadTool::MeasurePolygon {
                                    push_btn(&mut btns, format!("完成描面积({}点)", self.cad_poly_pts.len()), true, AppMsg::FinishPolygonMeasure);
                                    push_btn(&mut btns, "撤销上一点".into(), false, AppMsg::UndoPolygonPoint);
                                    push_btn(&mut btns, "清空描点".into(), false, AppMsg::ClearPolygonPoints);
                                }
                                if !self.cad_excluded_blocks.is_empty() {
                                    push_btn(&mut btns, format!("清除排除({})", self.cad_excluded_blocks.len()), false, AppMsg::ClearBlockExclusions);
                                }
                                if !self.cad_snap_text.is_empty() {
                                    btns.push(TextBlock::new().text(self.cad_snap_text.as_str()).foreground(fg_acc.clone())
                                        .font_size(11.5).vertical_alignment(VerticalAlignment::Center).into());
                                }
                            }
                            _ => {
                                push_cta(&mut btns, if narrow { "自动算量".into() } else { "⚙ 自动算量".into() }, AppMsg::GenerateComponentRows);
                                if !self.sheet_scopes.is_empty() {
                                    push_btn(&mut btns, "计算全部平面图幅".into(), false, AppMsg::GenerateAllPlanScopes);
                                }
                                push_btn(&mut btns, format!("映射模板（{} 条）▸", self.doc.mappings.len()), self.show_mapping, AppMsg::ToggleMappingPanel);
                                push_btn(&mut btns, "适应".into(), false, AppMsg::CadFitAdapt);
                                push_btn(&mut btns, "全图".into(), false, AppMsg::CadShowFullBounds);
                            }
                        }
                        // 第3批：当前步工具纵排左栏（图幅按钮同在此）
                        StackPanel::new().spacing(5.0).children(btns).into()
                    };
                    // beta.30 B5 步骤③层高表格：图幅/楼层/层高/层数/状态，
                    // 缺项标红；仅当前幅可编辑（点行选幅），其余只读
                    let storey_table: View = if disp_step == 2 {
                        let red = pal.danger_text; // beta.9 走调色板
                        let mut rows: Vec<View> = vec![
                            Grid::new().columns([GridLength::Pixel(150.0), GridLength::Pixel(110.0), GridLength::Pixel(110.0), GridLength::Pixel(80.0), GridLength::Star(1.0)])
                                .column_spacing(6.0).children((
                                    TextBlock::new().text("图幅").foreground(fg_mut.clone()).font_size(11.5).grid_column(0),
                                    TextBlock::new().text("楼层").foreground(fg_mut.clone()).font_size(11.5).grid_column(1),
                                    TextBlock::new().text("层高m").foreground(fg_mut.clone()).font_size(11.5).grid_column(2),
                                    TextBlock::new().text("层数").foreground(fg_mut.clone()).font_size(11.5).grid_column(3),
                                    TextBlock::new().text("状态").foreground(fg_mut.clone()).font_size(11.5).grid_column(4),
                                )).into(),
                        ];
                        if self.sheet_scopes.is_empty() {
                            let (whole_h, _) = self.whole_storey_height();
                            let confirmed = self.whole_storey_confirmed();
                            rows.push(Grid::new().columns([GridLength::Pixel(150.0), GridLength::Pixel(110.0), GridLength::Pixel(110.0), GridLength::Pixel(80.0), GridLength::Star(1.0)])
                                .column_spacing(6.0).children((
                                    TextBlock::new().text("整图").foreground(fg_pri.clone()).font_size(12.0).grid_column(0),
                                    TextBlock::new().text("—").foreground(fg_mut.clone()).font_size(12.0).grid_column(1),
                                    TextBlock::new().text(format!("{whole_h}")).foreground(if confirmed { fg_pri.clone() } else { Brush::Solid(red) }).font_size(12.0).grid_column(2),
                                    TextBlock::new().text("1（默认）").foreground(fg_mut.clone()).font_size(12.0).grid_column(3),
                                    Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(if confirmed { pal.btn_bg } else { pal.btn_active_bg }))
                                        .content(btn_txt_small(if confirmed { "✓层高已确认" } else { "未确认层高，点此确认" }, if confirmed { pal.text_pri } else { pal.sel_text }))
                                        .on_click(context.message(AppMsg::ConfirmWholeStoreyHeight)).grid_column(4),
                                )).into());
                        }
                        for (i, sc) in self.sheet_scopes.iter().enumerate() {
                            let kind = self.sheet_kinds_cache.get(i).copied().unwrap_or(SheetKind::Unknown);
                            let active = self.active_scope == Some(i);
                            let h_ok = sc.storey_height_m.is_some_and(|v| v > 0.0);
                            let floor_ok = !sc.floor.trim().is_empty();
                            let (status, status_red) = match kind {
                                SheetKind::Excluded => ("排除幅·不算量".to_string(), false),
                                SheetKind::Unknown => ("未知幅·逐幅核对".to_string(), false),
                                SheetKind::Plan if !h_ok && !floor_ok => ("缺层高、缺楼层".to_string(), true),
                                SheetKind::Plan if !h_ok => ("缺层高".to_string(), true),
                                SheetKind::Plan if !floor_ok => ("缺楼层".to_string(), true),
                                SheetKind::Plan => ("✓可算量".to_string(), false),
                            };
                            let name_btn = Button::new().resource_overrides(btn_feedback(&pal))
                                .background(Brush::Solid(if active { pal.btn_active_bg } else { pal.btn_bg }))
                                .content(btn_txt_small(&sc.name, if active { pal.sel_text } else { pal.text_pri }))
                                .on_click(context.message(AppMsg::SelectSheetScope(Some(i)))).grid_column(0);
                            if active {
                                rows.push(Grid::new().columns([GridLength::Pixel(150.0), GridLength::Pixel(110.0), GridLength::Pixel(110.0), GridLength::Pixel(80.0), GridLength::Star(1.0)])
                                    .column_spacing(6.0).children((
                                        name_btn,
                                        themed_text_box(&pal).placeholder_text("如6-12F").text(self.scope_floor_input.as_str())
                                            .on_text_changed(context.callback(msg_scope_floor)).grid_column(1),
                                        themed_text_box(&pal).placeholder_text("如5.5").text(self.scope_height_input.as_str())
                                            .on_text_changed(context.callback(msg_scope_height)).grid_column(2),
                                        themed_text_box(&pal).placeholder_text("如7").text(self.scope_floor_count_input.as_str())
                                            .on_text_changed(context.callback(msg_scope_floor_count)).grid_column(3),
                                        TextBlock::new().text(status).foreground(if status_red { Brush::Solid(red) } else { fg_mut.clone() })
                                            .font_size(12.0).vertical_alignment(VerticalAlignment::Center).grid_column(4),
                                    )).into());
                            } else {
                                rows.push(Grid::new().columns([GridLength::Pixel(150.0), GridLength::Pixel(110.0), GridLength::Pixel(110.0), GridLength::Pixel(80.0), GridLength::Star(1.0)])
                                    .column_spacing(6.0).children((
                                        name_btn,
                                        TextBlock::new().text(if floor_ok { sc.floor.clone() } else { "未填".into() })
                                            .foreground(if !floor_ok && kind == SheetKind::Plan { Brush::Solid(red) } else { fg_pri.clone() }).font_size(12.0).grid_column(1),
                                        TextBlock::new().text(match sc.storey_height_m { Some(h) => format!("{h}"), None => "未填".into() })
                                            .foreground(if !h_ok && kind == SheetKind::Plan { Brush::Solid(red) } else { fg_pri.clone() }).font_size(12.0).grid_column(2),
                                        TextBlock::new().text(match sc.floor_count { Some(n) => format!("{n}"), None => "1（默认）".into() })
                                            .foreground(fg_mut.clone()).font_size(12.0).grid_column(3),
                                        TextBlock::new().text(status).foreground(if status_red { Brush::Solid(red) } else { fg_mut.clone() }).font_size(12.0).grid_column(4),
                                    )).into());
                            }
                        }
                        if !self.storey_prefill_note.is_empty() {
                            rows.push(TextBlock::new().text(format!("层高：{}", self.storey_prefill_note))
                                .foreground(Brush::Solid(pal.warn)).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                        }
                        round_card(pal.grp1_bg, pal.border, Thickness::new(10.0, 7.0, 10.0, 7.0), 8.0,
                            StackPanel::new().spacing(4.0).children(rows)).into()
                    } else {
                        Grid::new().into()
                    };
                    let calib_view: View = {
                        let show_calib = self.calib_active
                            || self.scan_pdf_notice.is_some()
                            || cad.note.contains("手动量测");
                        if show_calib {
                            Grid::new()
                                .columns([GridLength::Auto, GridLength::Auto, GridLength::Pixel(84.0), GridLength::Auto, GridLength::Auto, GridLength::Pixel(110.0), GridLength::Auto])
                                .column_spacing(5.0)
                                .children((
                                    Button::new().resource_overrides(if self.calib_active { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if self.calib_active { pal.btn_active_bg } else { pal.btn_bg }))
                                        .content(btn_txt(if self.calib_active { "两点校准中(点两端)" } else { "两点校准" }, if self.calib_active { pal.sel_text } else { pal.text_pri }))
                                        .on_click(context.message(AppMsg::ToggleCalib)).grid_column(0),
                                    TextBlock::new().text(match self.calib_raw_dist {
                                        Some(raw) => format!("两点 {raw:.2} 单位 ="),
                                        None => "实际距离".into(),
                                    }).foreground(fg_mut.clone()).font_size(11.5).vertical_alignment(VerticalAlignment::Center).grid_column(1),
                                    themed_text_box(&pal).placeholder_text("米，如3.6").text(self.calib_meters_input.as_str())
                                        .on_text_changed(context.callback(msg_calib_meters)).grid_column(2),
                                    Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg))
                                        .content(btn_txt_bold("应用校准", pal.sel_text))
                                        .on_click(context.message(AppMsg::ApplyCalib)).grid_column(3),
                                    TextBlock::new().text("或手动比例").foreground(fg_mut.clone()).font_size(11.5).vertical_alignment(VerticalAlignment::Center).grid_column(4),
                                    themed_text_box(&pal).placeholder_text("米/单位，如0.001").text(self.manual_scale_input.as_str())
                                        .on_text_changed(context.callback(msg_manual_scale)).grid_column(5),
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt("应用比例", pal.text_pri))
                                        .on_click(context.message(AppMsg::ApplyManualScale)).grid_column(6),
                                )).into()
                        } else {
                            Grid::new().into()
                        }
                    };
                    // v1.2.0 P0-6 固定两行：第1行五步+警告+说明，
                    // 第2行当前步工具，右侧徽章不再裁切
                    // 第3批布局靠拢（不推倒现有组件）：左栏步骤+
                    // 图幅/当前步工具纵排可滚，中画布（工具浮角），
                    // 右墙段卡；层高表/横幅/校准/说明留中栏顶部
                    // 条件行，展开时才占画布上方高度。
                    let cad_left_panel = round_stretch(
                        pal.toolbar_bg, pal.border, Thickness::uniform(6.0), 8.0,
                        Grid::new().children((
                            ScrollViewer::new().content(
                                StackPanel::new().spacing(8.0).children((step_bar, step_tools)),
                            ),
                        )),
                    ).grid_column(0);
                    let cad_center_top: View = StackPanel::new().spacing(4.0).children((
                        storey_table,
                        scan_banner,
                        calib_view,
                        diag_banner,
                        help_view,
                    )).into();

                    let (cv_w, cv_h) = (eff_canvas_w, eff_canvas_h);
                    // beta.26 双缓冲 + 精确仿射预览：
                    // - 两槽 Border/Image 常驻同构（树形不变，交互中
                    //   不重建 Image 元素）；前台 opacity=1 显示，
                    //   后台 opacity=0 预解码，ImageOpened 后翻帧，
                    //   解码期间不露底色闪空白。
                    // - 每槽变换由「当前逻辑视图 vs 该帧渲染快照」
                    //   现算：a=s/s_frame，t=(c_frame-c)*s*k
                    //   (k=cv_w/960，Border scale 绕中心)。滚轮锚点
                    //   移动、相对倍率超限、拖拽+缩放叠加、换帧时
                    //   视图已变等旧跳变全部恒对齐，换帧不清变换。
                    // - 变换走 composition scale/translation（GPU
                    //   合成，不触发布局重排）；ScrollViewer 视口
                    //   严格裁剪溢出部分。
                    let cur_view = self.cad_current_view();
                    let frame_slot = |slot: usize| -> View {
                        let front = slot == self.cad_frame_front;
                        match &self.cad_frames[slot] {
                            Some(f) => {
                                let (a, tx, ty) = match cur_view {
                                    Some((s_cur, c_cur))
                                        if f.view.0 > 0.0
                                            && (front && self.cad_frame_view_valid
                                                || !front) =>
                                    {
                                        let k = cv_w / 960.0;
                                        (
                                            s_cur / f.view.0,
                                            (f.view.1 .0 - c_cur.0) * s_cur * k,
                                            (c_cur.1 - f.view.1 .1) * s_cur * k,
                                        )
                                    }
                                    _ => (1.0, 0.0, 0.0),
                                };
                                Border::new()
                                    .width(cv_w)
                                    .height(cv_h)
                                    .scale(a, a)
                                    .translation(tx, ty)
                                    .opacity(if front { 1.0 } else { 0.0 })
                                    .is_hit_test_visible(false)
                                    .content(
                                        Image::new()
                                            .source_data(EncodedImage::new(f.bytes.clone()))
                                            .on_opened(
                                                context.message(AppMsg::CadFrameOpened(f.seq)),
                                            )
                                            .on_failed(
                                                context.message(AppMsg::CadFrameFailed(f.seq)),
                                            )
                                            .stretch(Stretch::Fill)
                                            .width(cv_w)
                                            .height(cv_h),
                                    )
                                    .into()
                            }
                            None => Border::new()
                                .width(cv_w)
                                .height(cv_h)
                                .opacity(0.0)
                                .is_hit_test_visible(false)
                                .into(),
                        }
                    };
                    let preview_view: View = ScrollViewer::new()
                        .width(cv_w).height(cv_h)
                        .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                        .vertical_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                        .content(Grid::new().width(cv_w).height(cv_h).children((
                            frame_slot(0),
                            frame_slot(1),
                            TextBlock::new()
                                .text(
                                    if self.cad_frames[self.cad_frame_front].is_none() {
                                        "正在渲染图纸..."
                                    } else {
                                        ""
                                    },
                                )
                                .foreground(fg_mut.clone()),
                        )))
                        .into();
                    // 画布交互：左键拾取（5DIP 阈值区分拖拽）/ 中键拖拽平移 /
                    // 中键双击适应。滚轮与键盘经 tray WH_GETMESSAGE 线程钩子
                    // 截获（光标在画布内生效，不用先点画布）；左键双击放大已去掉。
                    let key_cb = context.callback(|a: CadKeyAction| AppMsg::CadKey(a));
                    let canvas_click = Border::new()
                        .width(cv_w).height(cv_h)
                        .horizontal_alignment(HorizontalAlignment::Center)
                        .vertical_alignment(VerticalAlignment::Center)
                        .background(Brush::Solid(Color::argb(255, 30, 34, 42)))
                        .content(preview_view)
                        .is_tab_stop(true)
                        .focus_on_pointer_release(true)
                        .capture_pointer_on_press(true)
                        .pointer_cursor(InputSystemCursorShape::SizeAll)
                        .on_pointer_pressed(context.callback(msg_canvas_pressed))
                        .on_pointer_moved(context.callback(msg_canvas_moved))
                        .on_pointer_released(context.callback(msg_canvas_released))
                        .on_pointer_exited(context.callback(|_info: PointerEventInfo| AppMsg::CadPointerExited))
                        .on_preview_key_down(RoutedCallback::new(move |info: KeyEventInfo| {
                            let action = match info.key {
                                VirtualKey::F => Some(CadKeyAction::FitBody),
                                VirtualKey::LEFT => Some(CadKeyAction::PanLeft),
                                VirtualKey::RIGHT => Some(CadKeyAction::PanRight),
                                VirtualKey::UP => Some(CadKeyAction::PanUp),
                                VirtualKey::DOWN => Some(CadKeyAction::PanDown),
                                // OEM +/-/0 与小键盘 +/-/0（VK 码）
                                VirtualKey(0xBB) | VirtualKey(0x6B) => Some(CadKeyAction::ZoomIn),
                                VirtualKey(0xBD) | VirtualKey(0x6D) => Some(CadKeyAction::ZoomOut),
                                VirtualKey(0x30) | VirtualKey(0x60) => Some(CadKeyAction::Reset),
                                VirtualKey(0x1B) => Some(CadKeyAction::Cancel),
                                _ => None,
                            };
                            match action {
                                Some(a) => { key_cb.call(a); true }
                                None => false,
                            }
                        }));
                    // 第3批：画布工具浮角（左上角浮层，常用工具
                    // 不占布局行；按钮区外画布照常拾取/拖拽）
                    let float_btn = |label: &str, active: bool, msg: AppMsg| {
                        Button::new()
                            .resource_overrides(if active { btn_feedback_sel(&pal) } else { btn_feedback(&pal) })
                            .background(Brush::Solid(if active { pal.sel_bg } else { pal.btn_bg }))
                            .padding(Thickness::new(8.0, 4.0, 8.0, 4.0))
                            .content(btn_txt_small(label, if active { pal.sel_text } else { pal.text_pri }))
                            .on_click(context.message(msg))
                    };
                    let canvas_float_tools: View = StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(4.0)
                        .horizontal_alignment(HorizontalAlignment::Left)
                        .vertical_alignment(VerticalAlignment::Top)
                        .margin(Thickness::new(10.0, 10.0, 0.0, 0.0))
                        .children((
                            float_btn("拾取", self.cad_tool == CadTool::Pick, AppMsg::SetCadTool(CadTool::Pick)),
                            float_btn("测长", self.cad_tool == CadTool::MeasureLength, AppMsg::SetCadTool(CadTool::MeasureLength)),
                            float_btn("点选面积", self.cad_tool == CadTool::MeasureArea, AppMsg::SetCadTool(CadTool::MeasureArea)),
                            float_btn("适应", false, AppMsg::CadFitAdapt),
                            float_btn("全图", false, AppMsg::CadShowFullBounds),
                        ))
                        .into();
                    let canvas_box = round_stretch(Color::argb(255, 30, 34, 42), pal.border, Thickness::uniform(6.0), 8.0, Grid::new().children((canvas_click, canvas_float_tools)));

                    // 评审顺序4 右栏页签：各区块只在对应页签构建/显示
                    // 图层=指认+图纸集+映射+图层列表；选中=选中对象+
                    // 确认入表；识别结果=几何+平法；待处理=待确认队列+
                    // 重导差异。入口不丢：相关动作自动切到对应页签。
                    let mut layer_items: Vec<View> = Vec::new();
                    let mut layer_list_items: Vec<View> = Vec::new();
                    let mut drawings_items: Vec<View> = Vec::new();
                    let mut sel_items: Vec<View> = Vec::new();
                    let mut result_items: Vec<View> = Vec::new();
                    let mut pending_items: Vec<View> = Vec::new();
                    // ---- beta.16 图层指认（预选清单，点类别修正，一次确认存映射） ----
                    if self.cad_side_tab == CadSideTab::Layers && self.show_layer_assign {
                        let mut items: Vec<View> = vec![
                            StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                TextBlock::new().text(format!("图层指认（{} 条，点类别按钮循环修正）", self.layer_assignments.len()))
                                    .foreground(fg_acc.clone()).font_size(12.5).vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt_small("确认指认", pal.sel_text))
                                    .on_click(context.message(AppMsg::ConfirmLayerAssign)),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("关闭", pal.text_pri))
                                    .on_click(context.message(AppMsg::CloseLayerAssign)),
                            )).into(),
                            TextBlock::new()
                                .text("确认后识别只在指认图层/图块配对：墙只来自墙体/混凝土墙层（混凝土墙单独进混凝土墙分部）、柱只来自柱子层、门窗只来自门窗层，家具/忽略层排除；指认存入工程随 .gcsp 保存")
                                .foreground(fg_mut.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap).into(),
                        ];
                        for (ai, a) in self.layer_assignments.iter().take(120).enumerate() {
                            items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg))
                                    .padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                    .content(btn_txt_small(a.kind.label(), pal.sel_text))
                                    .on_click(context.message(AppMsg::CycleAssignKind(ai))),
                                TextBlock::new()
                                    .text(format!("{}[{}]{}", if a.is_block { "图块 " } else { "图层 " }, a.name, if a.confirmed { "（已确认）" } else { "" }))
                                    .foreground(fg_pri.clone()).font_size(11.5)
                                    .text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center),
                            )).into());
                        }
                        if self.layer_assignments.len() > 120 {
                            items.push(TextBlock::new()
                                .text(format!("（共 {} 条，只显示前 120 条；其余按预选确认）", self.layer_assignments.len()))
                                .foreground(fg_mut.clone()).font_size(11.0).into());
                        }
                        layer_items.push(round_card(pal.grp1_bg, pal.sel_bar, Thickness::uniform(7.0), 6.0,
                            StackPanel::new().spacing(4.0).children(items)).into());
                    }
                    // ---- beta.9 几何识别结果（扫描后置顶展示，勾选后确认生成） ----
                    if self.cad_side_tab == CadSideTab::Results
                        && self.geo_scanned_for.as_deref() == Some(self.active_drawing_id().as_str())
                    {
                        let n_checked = self.geo_checked.iter().filter(|&&c| c).count();
                        let mut items: Vec<View> = vec![
                            StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                TextBlock::new().text(format!("几何识别（{} 条，已勾选 {}）", self.geo_candidates.len(), n_checked))
                                    .foreground(fg_acc.clone()).font_size(12.5).vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("全选", pal.text_pri))
                                    .on_click(context.message(AppMsg::SetAllGeoChecked(true))),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("全不选", pal.text_pri))
                                    .on_click(context.message(AppMsg::SetAllGeoChecked(false))),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("关闭", pal.text_pri))
                                    .on_click(context.message(AppMsg::CloseGeoPanel)),
                            )).into(),
                        ];
                        if self.geo_candidates.is_empty() {
                            items.push(TextBlock::new()
                                .text("未识别到墙/柱/门/窗几何候选，详见状态栏提示")
                                .foreground(fg_mut.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                        }
                        // beta.30 B8 按类别+图层+尺寸分组：组头整组勾选
                        // （三态）+展开，成员分页100；不再只显示前100条
                        {
                            let mut groups: BTreeMap<String, (String, Vec<usize>)> = BTreeMap::new();
                            for (ai, cand) in self.geo_candidates.iter().enumerate() {
                                let (key, title) = gcsp_cad::geo_group_key_title(cand);
                                groups.entry(key).or_insert_with(|| (title, Vec::new())).1.push(ai);
                            }
                            // beta.33 默认只展开待核对组（含低置信或未全勾），全勾高置信组收起
                            let default_open = false;
                            // beta.5 识别列表按材质分组呈现：墙段分
                            // 砌体/混凝土剪力/待指认/已排除四段
                            // （wall_bucket_basis 基于 is_concrete_
                            // wall/图层/可疑层/已确认指认），柱/门窗
                            // 殿后；段头计数为各段真实段数/已勾数。
                            // 段内仍按类别+图层+尺寸子组（组键不变，
                            // 整组勾选/展开/分页行为不变）。
                            let assignments = self.effective_assignments();
                            let section_of = |idxs: &[usize]| -> (u8, &'static str) {
                                let first = &self.geo_candidates[idxs[0]];
                                if first.kind == GeoKind::Wall {
                                    let (order, label, _) =
                                        wall_bucket_basis(first, &assignments);
                                    (order, label)
                                } else {
                                    (4, "柱 / 门窗")
                                }
                            };
                            // 各段真实计数（总段数, 已勾数, 总长m），
                            // 逐候选统计；beta.6 段头报总长防误伤
                            // （Hardy 评审 5：排除组尤其要看总长）
                            let mut section_counts: BTreeMap<u8, (usize, usize, f64)> =
                                BTreeMap::new();
                            for (ai, cand) in self.geo_candidates.iter().enumerate() {
                                let order = if cand.kind == GeoKind::Wall {
                                    wall_bucket_basis(cand, &assignments).0
                                } else {
                                    4
                                };
                                let e = section_counts.entry(order).or_insert((0, 0, 0.0));
                                e.0 += 1;
                                if cand.kind == GeoKind::Wall {
                                    e.2 += cand.length_m;
                                }
                                if self.geo_checked.get(ai).copied().unwrap_or(false) {
                                    e.1 += 1;
                                }
                            }
                            let mut group_list: Vec<(String, (String, Vec<usize>))> =
                                groups.into_iter().collect();
                            group_list.sort_by(|a, b| {
                                section_of(&a.1 .1)
                                    .0
                                    .cmp(&section_of(&b.1 .1).0)
                                    .then_with(|| a.0.cmp(&b.0))
                            });
                            let mut last_seg: Option<u8> = None;
                            for (key, (title, idxs)) in group_list {
                                let (seg, seg_label) = section_of(&idxs);
                                if last_seg != Some(seg) {
                                    last_seg = Some(seg);
                                    let (seg_total, seg_checked, seg_len) = section_counts
                                        .get(&seg)
                                        .copied()
                                        .unwrap_or((0, 0, 0.0));
                                    items.push(TextBlock::new()
                                        .text(format!(
                                            "— {seg_label}{} {seg_total} {}{}（已勾选 {seg_checked}）{} —",
                                            if seg < 4 { "墙段" } else { "" },
                                            if seg < 4 { "段" } else { "条" },
                                            if seg < 4 {
                                                format!("·总长{seg_len:.1}m")
                                            } else {
                                                String::new()
                                            },
                                            match seg {
                                                2 => "，已勾选进总计须指认（见汇总/导出警告）",
                                                3 => "，不按墙算量（误伤可在此组勾回/图层指认恢复）",
                                                _ => "",
                                            }
                                        ))
                                        .foreground(match seg {
                                            2 => Brush::Solid(pal.warn),
                                            3 | 4 => fg_mut.clone(),
                                            _ => fg_acc.clone(),
                                        })
                                        .font_size(11.5).into());
                                }
                                let g_checked = idxs.iter().filter(|&&i| self.geo_checked.get(i).copied().unwrap_or(false)).count();
                                let low = idxs.iter().filter(|&&i| self.geo_candidates[i].confidence < 0.6).count();
                                let (cmin, cmax) = idxs.iter().fold((1.0f64, 0.0f64), |(lo, hi), &i| {
                                    let c = self.geo_candidates[i].confidence;
                                    (lo.min(c), hi.max(c))
                                });
                                let needs_review = low > 0 || g_checked < idxs.len();
                                // beta.34 A6 组标题明示可疑/S-待指认
                                let susp_tag = {
                                    let first = &self.geo_candidates[idxs[0]];
                                    if first.kind == GeoKind::Wall && is_structural_reference_layer(&first.layer) {
                                        "（S-结构参照·待指认）"
                                    } else if first.kind == GeoKind::Wall && is_suspicious_wall_layer(&first.layer) {
                                        "（可疑图层·待核对）"
                                    } else { "" }
                                };
                                let open = (default_open || needs_review) && !self.geo_expanded_groups.contains(&format!("!{key}"))
                                    || self.geo_expanded_groups.contains(&key);
                                let tri = if g_checked == idxs.len() { "✓" } else if g_checked == 0 { "○" } else { "–" };
                                items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                        .content(btn_txt_small(if open { "▾" } else { "▸" }, pal.text_pri))
                                        .on_click(context.message(AppMsg::ToggleGeoGroup(key.clone()))),
                                    Button::new().resource_overrides(if g_checked > 0 { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if g_checked > 0 { pal.btn_active_bg } else { pal.btn_bg })).padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                        .content(btn_txt_small(tri, if g_checked > 0 { pal.sel_text } else { pal.text_pri }))
                                        .on_click(context.message(AppMsg::SetGeoGroupChecked(key.clone()))),
                                    TextBlock::new().text(format!("{}{susp_tag} 共{} 已勾{} 置信{:.0}-{:.0}%{}{}", title.rsplit("$0$").next().unwrap_or(&title), idxs.len(), g_checked, cmin * 100.0, cmax * 100.0,
                                        if low > 0 { format!("（低置信{low}）") } else { String::new() },
                                        {
                                            let glen: f64 = idxs.iter().map(|&i| self.geo_candidates[i].length_m).sum();
                                            if self.geo_candidates[idxs[0]].kind == GeoKind::Wall && glen > 0.0 {
                                                format!(" 总长{glen:.1}m")
                                            } else { String::new() }
                                        }))
                                        .foreground(fg_acc.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center),
                                )).into());
                                if open {
                                    let vis = self.geo_group_visible.get(&key).copied().unwrap_or(100);
                                    for &ai in idxs.iter().take(vis) {
                                        let cand = &self.geo_candidates[ai];
                                        let checked = self.geo_checked.get(ai).copied().unwrap_or(false);
                                        // v1.2.0 P1-11 精简行：长·厚·置信·短图层
                                        let size_txt: String = match cand.kind {
                                            GeoKind::Wall => format!("长{:.2}m · 厚{:.0}mm", cand.length_m, cand.width_m*1000.0),
                                            GeoKind::Column => format!("{:.0}×{:.0}mm", cand.length_m*1000.0, cand.width_m*1000.0),
                                            GeoKind::Door => format!("宽{:.2}m", cand.length_m),
                                            GeoKind::Window => format!("宽{:.2}m", cand.length_m),
                                        };
                                        // 墙段行显示材质判定依据
                                        // （后端 basis 优先，见
                                        // wall_bucket_basis）
                                        let detail: String = if cand.kind == GeoKind::Wall {
                                            format!("{} · {:.0}% · {} · 判定：{}",
                                                size_txt, cand.confidence * 100.0,
                                                short_layer_name(&cand.layer),
                                                wall_bucket_basis(cand, &assignments).2)
                                        } else {
                                            format!("{} · {:.0}% · {}",
                                                size_txt, cand.confidence * 100.0, short_layer_name(&cand.layer))
                                        };
                                        items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                            Button::new().resource_overrides(if checked { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if checked { pal.btn_active_bg } else { pal.btn_bg }))
                                                .padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                                .content(btn_txt_small(if checked { "✓" } else { "○" }, if checked { pal.sel_text } else { pal.text_pri }))
                                                .on_click(context.message(AppMsg::ToggleGeoChecked(ai))),
                                            Button::new().resource_overrides(if self.geo_selected == Some(ai) { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if self.geo_selected == Some(ai) { pal.btn_active_bg } else { pal.btn_bg }))
                                                .padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                                .content(btn_txt_small(&format!("定位#{}", ai + 1), if self.geo_selected == Some(ai) { pal.sel_text } else { pal.text_pri }))
                                                .on_click(context.message(AppMsg::LocateGeoCandidate(ai))),
                                            TextBlock::new().text(detail)
                                                .foreground(if checked { fg_pri.clone() } else { fg_mut.clone() })
                                                .font_size(11.5).text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center),
                                        )).into());
                                    }
                                    if idxs.len() > vis {
                                        items.push(Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg))
                                            .content(btn_txt_small(&format!("再显示100（已显示{vis}/共{}，整组勾选作用全组）", idxs.len()), pal.text_pri))
                                            .on_click(context.message(AppMsg::MoreGeoGroup(key.clone()))).into());
                                    }
                                }
                            }
                        }
                        if !self.geo_candidates.is_empty() {
                            items.push(Button::new().resource_overrides(btn_feedback(&pal)).horizontal_alignment(HorizontalAlignment::Stretch)
                                .background(Brush::Solid(pal.btn_active_bg)).padding(Thickness::new(10.0, 6.0, 10.0, 6.0))
                                .content(btn_txt(&format!("确认按类型生成计算行（{n_checked} 条）"), pal.sel_text))
                                .on_click(context.message(AppMsg::ConfirmGenerateGeoRows)).into());
                            items.push(TextBlock::new()
                                .text(format!(
                                        "墙砌筑/柱混凝土按 m³：墙（长×层高-洞口）×墙厚、柱截面×柱高；门窗按规格宽×高以樘计量（高为参数/占位请按实际改），洞口面积量测仅供墙体扣减不作结算；重复生成自动替换本图纸旧 [几何识别] 行，人工覆盖行保留{}",
                                        {
                                            let fb = self.geo_feedback.summary_text();
                                            if fb.is_empty() {
                                                String::new()
                                            } else {
                                                format!("；{fb}（勾选/取消自动记录并微调下次默认勾选阈值）")
                                            }
                                        }
                                    ))
                                .foreground(fg_mut.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap).into());
                        }
                        result_items.push(round_card(pal.grp1_bg, pal.sel_bar, Thickness::uniform(7.0), 6.0,
                            StackPanel::new().spacing(4.0).children(items)).into());
                    }
                    // ---- 平法钢筋识别结果（扫描后置顶展示，勾选后确认生成） ----
                    if self.cad_side_tab == CadSideTab::Results
                        && self.rebar_scanned_for.as_deref() == Some(self.active_drawing_id().as_str())
                    {
                        let n_checked = self.rebar_checked.iter().filter(|&&c| c).count();
                        let mut items: Vec<View> = vec![
                            StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                TextBlock::new().text(format!("钢筋平法识别（{} 条，已勾选 {}）", self.rebar_annotations.len(), n_checked))
                                    .foreground(fg_acc.clone()).font_size(12.5).vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("全选", pal.text_pri))
                                    .on_click(context.message(AppMsg::SetAllRebarChecked(true))),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("全不选", pal.text_pri))
                                    .on_click(context.message(AppMsg::SetAllRebarChecked(false))),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("关闭", pal.text_pri))
                                    .on_click(context.message(AppMsg::CloseRebarPanel)),
                            )).into(),
                        ];
                        if self.rebar_annotations.is_empty() {
                            items.push(TextBlock::new()
                                .text("未识别到平法钢筋标注（或当前图纸无文字标注），详见状态栏提示")
                                .foreground(fg_mut.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                        }
                        // beta.30 B8 平法同样分组整组勾选可展开
                        {
                            let mut groups: BTreeMap<String, (String, Vec<usize>)> = BTreeMap::new();
                            for (ai, ann) in self.rebar_annotations.iter().enumerate() {
                                let (key, title) = gcsp_cad::rebar_group_key_title(ann);
                                groups.entry(key).or_insert_with(|| (title, Vec::new())).1.push(ai);
                            }
                            let default_open = false; // beta.33 同几何：只展开待核对组
                            for (key, (title, idxs)) in groups {
                                let g_checked = idxs.iter().filter(|&&i| self.rebar_checked.get(i).copied().unwrap_or(false)).count();
                                let needs_review = g_checked < idxs.len();
                                let open = (default_open || needs_review) && !self.rebar_expanded_groups.contains(&format!("!{key}"))
                                    || self.rebar_expanded_groups.contains(&key);
                                let tri = if g_checked == idxs.len() { "✓" } else if g_checked == 0 { "○" } else { "–" };
                                items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                        .content(btn_txt_small(if open { "▾" } else { "▸" }, pal.text_pri))
                                        .on_click(context.message(AppMsg::ToggleRebarGroup(key.clone()))),
                                    Button::new().resource_overrides(if g_checked > 0 { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if g_checked > 0 { pal.btn_active_bg } else { pal.btn_bg })).padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                        .content(btn_txt_small(tri, if g_checked > 0 { pal.sel_text } else { pal.text_pri }))
                                        .on_click(context.message(AppMsg::SetRebarGroupChecked(key.clone()))),
                                    TextBlock::new().text(format!("{} 共{} 已勾{}", title.rsplit("$0$").next().unwrap_or(&title), idxs.len(), g_checked))
                                        .foreground(fg_acc.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center),
                                )).into());
                                if open {
                                    let vis = self.rebar_group_visible.get(&key).copied().unwrap_or(100);
                                    for &ai in idxs.iter().take(vis) {
                                        let ann = &self.rebar_annotations[ai];
                                        let checked = self.rebar_checked.get(ai).copied().unwrap_or(false);
                                        let mut detail: Vec<String> = vec![format!("[{}] {}", rebar_kind_label(&ann.kind), ann.raw)];
                                        if let Some(m) = ann.member.as_deref().map(str::trim).filter(|m| !m.is_empty()) { detail.push(format!("构件 {m}")); }
                                        if let Some(c) = ann.count.filter(|&c| c > 0) { detail.push(format!("{c} 根")); }
                                        if let Some(dia) = ann.diameter_mm.filter(|v| *v > 0.0) { detail.push(format!("Φ{}", fmt_rebar_num(dia))); }
                                        if let Some((dense, sparse)) = ann.spacing_mm {
                                            match sparse {
                                                Some(sparse) => detail.push(format!("@{}/{}", fmt_rebar_num(dense), fmt_rebar_num(sparse))),
                                                None => detail.push(format!("@{}", fmt_rebar_num(dense))),
                                            }
                                        }
                                        if let Some((b, h)) = ann.section_mm { detail.push(format!("截面 {}×{}", fmt_rebar_num(b), fmt_rebar_num(h))); }
                                        if let Some(spans) = ann.spans { detail.push(format!("{spans} 跨")); }
                                        detail.push(format!("置信度 {:.0}%", rebar_confidence_pct(ann.confidence)));
                                        detail.push(short_layer_name(&ann.layer).to_string());
                                        items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                            Button::new().resource_overrides(if checked { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if checked { pal.btn_active_bg } else { pal.btn_bg }))
                                                .padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                                .content(btn_txt_small(if checked { "✓" } else { "○" }, if checked { pal.sel_text } else { pal.text_pri }))
                                                .on_click(context.message(AppMsg::ToggleRebarChecked(ai))),
                                            Button::new().resource_overrides(if self.rebar_selected == Some(ai) { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if self.rebar_selected == Some(ai) { pal.btn_active_bg } else { pal.btn_bg }))
                                                .padding(Thickness::new(6.0, 3.0, 6.0, 3.0))
                                                .content(btn_txt_small(&format!("定位#{}", ai + 1), if self.rebar_selected == Some(ai) { pal.sel_text } else { pal.text_pri }))
                                                .on_click(context.message(AppMsg::LocateRebarAnnotation(ai))),
                                            TextBlock::new().text(detail.join(" · "))
                                                .foreground(if checked { fg_pri.clone() } else { fg_mut.clone() })
                                                .font_size(11.5).text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center),
                                        )).into());
                                    }
                                    if idxs.len() > vis {
                                        items.push(Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg))
                                            .content(btn_txt_small(&format!("再显示100（已显示{vis}/共{}）", idxs.len()), pal.text_pri))
                                            .on_click(context.message(AppMsg::MoreRebarGroup(key.clone()))).into());
                                    }
                                }
                            }
                        }
                        if !self.rebar_annotations.is_empty() {
                            items.push(Button::new().resource_overrides(btn_feedback(&pal)).horizontal_alignment(HorizontalAlignment::Stretch)
                                .background(Brush::Solid(pal.btn_active_bg)).padding(Thickness::new(10.0, 6.0, 10.0, 6.0))
                                .content(btn_txt(&format!("确认生成钢筋行（{n_checked} 条）"), pal.sel_text))
                                .on_click(context.message(AppMsg::ConfirmGenerateRebarRows)).into());
                            items.push(TextBlock::new()
                                .text("生成公式中单根长度/构件长度为占位 1m，必须人工确认修改；重复生成自动替换旧 [平法识别] 行")
                                .foreground(fg_mut.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap).into());
                        }
                        result_items.push(round_card(pal.grp1_bg, pal.sel_bar, Thickness::uniform(7.0), 6.0,
                            StackPanel::new().spacing(4.0).children(items)).into());
                    }
                    // ---- 右侧三段式 ① 选中对象卡（选中页签） ----
                    if self.cad_side_tab == CadSideTab::Selected {
                        let sel_txt = match &self.cad_selected_region {
                            Some((l, ri)) => {
                                let no = region_global_number(cad, l, *ri).unwrap_or(ri + 1);
                                let area = cad.layers.get(l).and_then(|st| st.closed_regions.get(*ri))
                                    .map(|r| format!("面积 {}m²，周长 {:.3}m", fmt_qty(r.area_raw * scale * scale, d), r.perimeter_raw * scale))
                                    .unwrap_or_default();
                                format!("{}闭合环 #{} [{}] {}", classify_layer_category(l).label(), no, l, area)
                            }
                            None => match &self.picked_wall {
                                Some(p) => format!(
                                    "墙段 {} 长{:.2}m（只高亮本段）",
                                    p.record.id, p.record.length_m
                                ),
                                None => match &self.cad_highlight_layer {
                                    Some(l) => format!(
                                        "图层 [{}]（{}）",
                                        l,
                                        classify_layer_category(l).label()
                                    ),
                                    None => {
                                        "未选中对象（拾取工具点一笔墙，或用测量工具取量）".into()
                                    }
                                },
                            },
                        };
                        sel_items.push(round_card(pal.row_sel, pal.sel_bar, Thickness::uniform(7.0), 6.0,
                            StackPanel::new().spacing(3.0).children((
                                TextBlock::new().text("① 选中对象").foreground(fg_acc.clone()).font_size(12.5),
                                TextBlock::new().text(sel_txt).foreground(fg_pri.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap),
                                TextBlock::new().text(format!("工具：{}  {}", self.cad_tool.label(), self.cad_snap_text))
                                    .foreground(fg_mut.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap),
                            ))).into());
                    }
                    // ---- v1.3.0-beta.1 逐笔墙段卡（选中页签）----
                    // 选中逐笔行（计算书点行/来源定位）后在此逐段
                    // 核对：L/H/T/来源/算式/标记 + 人工扣减/逐段
                    // 高度/确认/中点拆分；未关联段几何明示。
                    if self.cad_side_tab == CadSideTab::Selected {
                        let seg_row = self.selected_row_idx.and_then(|i| {
                            self.doc.rows.get(i).filter(|r| r.seg.is_some()).map(|r| (i, r))
                        });
                        let mut items: Vec<View> = vec![
                            TextBlock::new()
                                .text("② 逐笔墙段")
                                .foreground(fg_acc.clone())
                                .font_size(12.5)
                                .into(),
                        ];
                        match seg_row {
                            Some((seg_idx, row)) => {
                                let seg = row.seg.as_ref().unwrap();
                                // beta.3 段卡头：标题+状态灯→大号结果→L/H/T三列小卡→算式
                                let seg_qty = self.cached_evals.get(seg_idx)
                                    .and_then(|e| e.expr_value.clone().ok())
                                    .map(|v| format!("{v:.3} {}", row.unit))
                                    .unwrap_or_else(|| "—".into());
                                items.push(TextBlock::new()
                                    .text(format!("{} {} {}", if seg.confirmed { "🟢" } else { "🔴" }, seg.id, if seg.confirmed { "已确认" } else { "待核对" }))
                                    .foreground(fg_pri.clone()).font_size(13.0).into());
                                items.push(TextBlock::new().text(seg_qty)
                                    .foreground(Brush::Solid(pal.text_qty)).font_size(20.0).into());
                                {
                                    let h_txt = seg.height_m.map(|h| format!("{h:.2}m逐段")).unwrap_or_else(|| "组净高".into());
                                    let cards: Vec<View> = [
                                        format!("L 净长\n{:.2}m", seg.length_m),
                                        format!("H 高度\n{h_txt}"),
                                        format!("T 墙厚\n{}mm{}", (seg.effective_thickness_m()*1000.0).round() as i64, if seg.manual_thickness_m.is_some() { "改" } else { "" }),
                                    ].into_iter().map(|t| round_card(pal.grp2_bg, pal.border, Thickness::uniform(6.0), 6.0,
                                        TextBlock::new().text(t).foreground(fg_pri.clone()).font_size(11.5)).into()).collect();
                                    items.push(Grid::new().columns([GridLength::Star(1.0),GridLength::Star(1.0),GridLength::Star(1.0)])
                                        .column_spacing(4.0).children(cards).into());
                                }
                                items.push(
                                    TextBlock::new()
                                        .text(seg_summary_text(seg))
                                        .foreground(fg_pri.clone())
                                        .font_size(11.5)
                                        .text_wrapping(TextWrapping::Wrap)
                                        .into(),
                                );
                                items.push(
                                    TextBlock::new()
                                        .text(format!(
                                            "来源：图纸{}{}{}；算式：{}",
                                            if seg.drawing_id.is_empty() {
                                                "未关联".to_string()
                                            } else {
                                                seg.drawing_id.clone()
                                            },
                                            if seg.scope_name.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" / 图幅「{}」", seg.scope_name)
                                            },
                                            if seg.layer.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" / 图层[{}]", seg.layer)
                                            },
                                            row.formula
                                        ))
                                        .foreground(fg_mut.clone())
                                        .font_size(11.0)
                                        .text_wrapping(TextWrapping::Wrap)
                                        .into(),
                                );
                                // 段卡显示材质判定依据（beta.6 优先
                                // 段记录存的 basis，旧数据现生成兜底）
                                items.push(
                                    TextBlock::new()
                                        .text(seg_material_basis(
                                            seg,
                                            &self.effective_assignments(),
                                        ))
                                        .foreground(fg_mut.clone())
                                        .font_size(11.0)
                                        .text_wrapping(TextWrapping::Wrap)
                                        .into(),
                                );
                                if !seg.has_geometry() {
                                    items.push(
                                        TextBlock::new()
                                            .text("⚠ 未关联段几何（无端点记录），图上无法圈段；重新生成自动算量后可精确定位")
                                            .foreground(Brush::Solid(pal.warn))
                                            .font_size(11.0)
                                            .text_wrapping(TextWrapping::Wrap)
                                            .into(),
                                    );
                                }
                                // 本段已自动扣明细（段记录 auto_deductions，
                                // 旧数据退回公式解析）
                                let auto_deds = seg_auto_deductions(seg, &row.formula);
                                if auto_deds.is_empty() {
                                    items.push(
                                        TextBlock::new()
                                            .text("本段已自动扣：无（无洞口/柱重叠/构造柱自动扣减）")
                                            .foreground(fg_mut.clone())
                                            .font_size(11.5)
                                            .text_wrapping(TextWrapping::Wrap)
                                            .into(),
                                    );
                                } else {
                                    let total: f64 = auto_deds.iter().map(|(_, v)| v).sum();
                                    let detail = auto_deds
                                        .iter()
                                        .map(|(label, v)| format!("{label} −{v:.4}m³"))
                                        .collect::<Vec<_>>()
                                        .join("；");
                                    items.push(
                                        TextBlock::new()
                                            .text(format!(
                                                "本段已自动扣合计 {total:.4}m³：{detail}"
                                            ))
                                            .foreground(fg_pri.clone())
                                            .font_size(11.5)
                                            .text_wrapping(TextWrapping::Wrap)
                                            .into(),
                                    );
                                }
                                // beta.3 洞口扣减显式条
                                {
                                    let openings: Vec<_> = seg.auto_deductions.iter()
                                        .filter(|d| d.source_key.contains("opening") || d.source_keys.iter().any(|k| !k.is_empty()))
                                        .collect();
                                    let open_total: f64 = seg.auto_deductions.iter()
                                        .filter(|d| d.source_key.contains("opening")).map(|d| d.amount_m3).sum();
                                    if open_total <= 1e-9 {
                                        items.push(round_card(pal.grp2_bg, pal.border, Thickness::new(8.0,5.0,8.0,5.0), 6.0,
                                            TextBlock::new().text("✓ 无挂载门窗洞口，自动扣减 0.000 m³（本段未挂载洞口；若图上有门窗未识别，请人工扣减并注明）")
                                            .foreground(fg_pri.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap)).into());
                                    } else {
                                        let detail = openings.iter().map(|d| format!("{} −{:.3}m³", if d.source_keys.is_empty() { seg.id.clone() } else { d.source_keys.join("/") }, d.amount_m3)).collect::<Vec<_>>().join("；");
                                        items.push(TextBlock::new().text(format!("洞口扣减 {open_total:.3}m³：{detail}"))
                                            .foreground(fg_pri.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                                    }
                                }
                                // beta.3 同段关联行（同 seg.id 非当前行，如抹灰）
                                {
                                    let related: Vec<(usize,String)> = self.doc.rows.iter().enumerate()
                                        .filter(|(i,r)| *i != seg_idx && r.seg.as_ref().map(|sg| sg.id.as_str()) == Some(seg.id.as_str()))
                                        .map(|(i,r)| (i, r.name.clone())).collect();
                                    if !related.is_empty() {
                                        items.push(TextBlock::new().text("同段关联行（点击跳转）").foreground(fg_acc.clone()).font_size(11.5).into());
                                        for (ri, rname) in related {
                                            items.push(Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small(&rname, pal.text_acc))
                                                .on_click(context.message(AppMsg::SelectRow(ri))).into());
                                        }
                                    }
                                }
                                // beta.3 调整此段折叠：已有人工扣减/逐段高自动展开
                                let seg_edit_open = self.seg_edit_expanded || seg.manual_deduction_m3 > 1e-9 || seg.height_m.is_some() || seg.manual_thickness_m.is_some();
                                items.push(Button::new().resource_overrides(if seg_edit_open { btn_feedback_sel(&pal) } else { btn_feedback(&pal) })
                                    .background(Brush::Solid(if seg_edit_open { pal.sel_bg } else { pal.btn_bg }))
                                    .content(btn_txt_small(if seg_edit_open { "▾ 调整此段" } else { "▸ 调整此段" }, if seg_edit_open { pal.sel_text } else { pal.text_pri }))
                                    .on_click(context.message(AppMsg::ToggleSegEditExpanded)).into());
                                if seg_edit_open {
                                // 人工扣减：类型选择 + 宽×高×墙厚 或 直接 m³ + 说明
                                items.push(
                                    TextBlock::new()
                                        .text("人工扣减（与自动扣减分开记账、防双扣）")
                                        .foreground(fg_acc.clone())
                                        .font_size(11.5)
                                        .into(),
                                );
                                // 人工扣减类型（构造柱/门窗/其他）+ 来源键：
                                // 落盘 manual_deduction_kind/source_key
                                {
                                    let mut type_btns: Vec<View> = vec![
                                        TextBlock::new()
                                            .text("扣减类型")
                                            .foreground(fg_mut.clone())
                                            .font_size(11.5)
                                            .vertical_alignment(VerticalAlignment::Center)
                                            .into(),
                                    ];
                                    for (ti, label) in SEG_MANUAL_TYPES.iter().enumerate() {
                                        let active = self.seg_manual_type == ti as u8;
                                        type_btns.push(
                                            Button::new()
                                                .resource_overrides(if active {
                                                    btn_feedback_sel(&pal)
                                                } else {
                                                    btn_feedback(&pal)
                                                })
                                                .background(Brush::Solid(if active {
                                                    pal.sel_bg
                                                } else {
                                                    pal.btn_bg
                                                }))
                                                .content(btn_txt_small(
                                                    &check_label(active, label),
                                                    if active {
                                                        pal.sel_text
                                                    } else {
                                                        pal.text_pri
                                                    },
                                                ))
                                                .on_click(context.message(
                                                    AppMsg::SetSegManualType(ti as u8),
                                                ))
                                                .into(),
                                        );
                                    }
                                    items.push(
                                        StackPanel::new()
                                            .orientation(Orientation::Horizontal)
                                            .spacing(5.0)
                                            .children(type_btns)
                                            .into(),
                                    );
                                    // 来源键（构造柱编号/门窗编号）：与自动扣
                                    // 来源键相等即确定双扣，填了可精确判定
                                    items.push(
                                        Grid::new()
                                            .columns([
                                                GridLength::Pixel(64.0),
                                                GridLength::Star(1.0),
                                            ])
                                            .column_spacing(6.0)
                                            .children((
                                                TextBlock::new()
                                                    .text("来源键")
                                                    .foreground(fg_mut.clone())
                                                    .font_size(11.5)
                                                    .vertical_alignment(
                                                        VerticalAlignment::Center,
                                                    )
                                                    .grid_column(0),
                                                themed_text_box(&pal)
                                                    .placeholder_text(
                                                        "如 GZ1 / C1515（可空，填了防双扣更准）",
                                                    )
                                                    .text(self.seg_manual_source_input.as_str())
                                                    .on_text_changed(context.callback(
                                                        |t: Rc<str>| {
                                                            AppMsg::EditSegManualSource(
                                                                t.to_string(),
                                                            )
                                                        },
                                                    ))
                                                    .grid_column(1),
                                            ))
                                            .into(),
                                    );
                                    // 与自动扣重合提醒（core 同口径判定）：
                                    // 候选量取已填 m³/宽高估算/已落盘量，
                                    // 未填量时按假设量提前提醒选型风险
                                    let candidate_m3 = self
                                        .seg_manual_m3_input
                                        .trim()
                                        .parse::<f64>()
                                        .ok()
                                        .filter(|v| *v > 1e-9)
                                        .or_else(|| {
                                            let w = self
                                                .seg_manual_w_input
                                                .trim()
                                                .parse::<f64>()
                                                .ok()?;
                                            let h = self
                                                .seg_manual_h_input
                                                .trim()
                                                .parse::<f64>()
                                                .ok()?;
                                            Some(w * h * seg.thickness_m)
                                        })
                                        .filter(|v| *v > 1e-9)
                                        .unwrap_or(if seg.manual_deduction_m3 > 1e-9 {
                                            seg.manual_deduction_m3
                                        } else {
                                            1.0
                                        });
                                    let overlap = check_manual_deduction_overlap(
                                        seg_manual_kind(self.seg_manual_type),
                                        &self.seg_manual_source_input,
                                        candidate_m3,
                                        &seg.auto_deductions,
                                    );
                                    if overlap.is_overlap() {
                                        items.push(
                                            round_card(
                                                pal.amber_bg,
                                                pal.amber_border,
                                                Thickness::new(8.0, 5.0, 8.0, 5.0),
                                                6.0,
                                                TextBlock::new()
                                                    .text(format!("⚠ {}", overlap.message))
                                                    .foreground(Brush::Solid(pal.amber_text))
                                                    .font_size(11.5)
                                                    .text_wrapping(TextWrapping::Wrap),
                                            )
                                            .into(),
                                        );
                                    } else if seg.auto_deductions.is_empty()
                                        && !auto_deds.is_empty()
                                        && self.seg_manual_type != 2
                                    {
                                        // 旧数据无 auto_deductions 明细时 core
                                        // 判定无据，退回同类提示
                                        items.push(
                                            round_card(
                                                pal.amber_bg,
                                                pal.amber_border,
                                                Thickness::new(8.0, 5.0, 8.0, 5.0),
                                                6.0,
                                                TextBlock::new()
                                                    .text("⚠ 本段公式内已有同类自动扣减（见上方明细，旧数据无来源键），人工再扣请确认不是同一处，避免双扣")
                                                    .foreground(Brush::Solid(pal.amber_text))
                                                    .font_size(11.5)
                                                    .text_wrapping(TextWrapping::Wrap),
                                            )
                                            .into(),
                                        );
                                    }
                                }
                                items.push(
                                    Grid::new()
                                        .columns([
                                            GridLength::Star(1.0),
                                            GridLength::Star(1.0),
                                            GridLength::Auto,
                                        ])
                                        .column_spacing(4.0)
                                        .children((
                                            themed_text_box(&pal)
                                                .placeholder_text("宽 m")
                                                .text(self.seg_manual_w_input.as_str())
                                                .on_text_changed(
                                                    context.callback(msg_seg_manual_w),
                                                )
                                                .grid_column(0),
                                            themed_text_box(&pal)
                                                .placeholder_text("高 m")
                                                .text(self.seg_manual_h_input.as_str())
                                                .on_text_changed(
                                                    context.callback(msg_seg_manual_h),
                                                )
                                                .grid_column(1),
                                            Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small(
                                                    "宽×高×墙厚扣减",
                                                    pal.text_pri,
                                                ))
                                                .on_click(context.message(
                                                    AppMsg::ApplySegManualArea,
                                                ))
                                                .grid_column(2),
                                        ))
                                        .into(),
                                );
                                items.push(
                                    Grid::new()
                                        .columns([
                                            GridLength::Star(1.0),
                                            GridLength::Auto,
                                            GridLength::Auto,
                                        ])
                                        .column_spacing(4.0)
                                        .children((
                                            themed_text_box(&pal)
                                                .placeholder_text("直接扣减 m³")
                                                .text(self.seg_manual_m3_input.as_str())
                                                .on_text_changed(
                                                    context.callback(msg_seg_manual_m3),
                                                )
                                                .grid_column(0),
                                            Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small("按m³扣减", pal.text_pri))
                                                .on_click(context.message(
                                                    AppMsg::ApplySegManualM3,
                                                ))
                                                .grid_column(1),
                                            Button::new().resource_overrides(btn_feedback_danger(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small("清除扣减", pal.text_pri))
                                                .on_click(context.message(
                                                    AppMsg::ClearSegManual,
                                                ))
                                                .grid_column(2),
                                        ))
                                        .into(),
                                );
                                items.push(
                                    themed_text_box(&pal)
                                        .placeholder_text("扣减说明（如：洞口未识别/现场签证）")
                                        .text(self.seg_manual_note_input.as_str())
                                        .on_text_changed(context.callback(msg_seg_manual_note))
                                        .into(),
                                );
                                // 逐段高度
                                items.push(
                                    Grid::new()
                                        .columns([
                                            GridLength::Star(1.0),
                                            GridLength::Auto,
                                            GridLength::Auto,
                                        ])
                                        .column_spacing(4.0)
                                        .children((
                                            themed_text_box(&pal)
                                                .placeholder_text("逐段高度 m（空=组净高）")
                                                .text(self.seg_height_input.as_str())
                                                .on_text_changed(
                                                    context.callback(msg_seg_height),
                                                )
                                                .grid_column(0),
                                            Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small("设逐段高", pal.text_pri))
                                                .on_click(context.message(
                                                    AppMsg::ApplySegHeight,
                                                ))
                                                .grid_column(1),
                                            Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small("恢复净高", pal.text_pri))
                                                .on_click(context.message(
                                                    AppMsg::ClearSegHeight,
                                                ))
                                                .grid_column(2),
                                        ))
                                        .into(),
                                );
                                // 改墙厚（第3批）：洞口扣减按新旧厚比例换算
                                items.push(
                                    Grid::new()
                                        .columns([
                                            GridLength::Star(1.0),
                                            GridLength::Auto,
                                            GridLength::Auto,
                                        ])
                                        .column_spacing(4.0)
                                        .children((
                                            themed_text_box(&pal)
                                                .placeholder_text("改墙厚 mm（空=图示厚）")
                                                .text(self.seg_thickness_input.as_str())
                                                .on_text_changed(
                                                    context.callback(msg_seg_thickness),
                                                )
                                                .grid_column(0),
                                            Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small("改墙厚", pal.text_pri))
                                                .on_click(context.message(
                                                    AppMsg::ApplySegThickness,
                                                ))
                                                .grid_column(1),
                                            Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small("恢复图示厚", pal.text_pri))
                                                .on_click(context.message(
                                                    AppMsg::ClearSegThickness,
                                                ))
                                                .grid_column(2),
                                        ))
                                        .into(),
                                );
                                }
                                items.push(
                                    StackPanel::new()
                                        .orientation(Orientation::Horizontal)
                                        .spacing(5.0)
                                        .children((
                                            Button::new().resource_overrides(if seg.confirmed {
                                                    btn_feedback_sel(&pal)
                                                } else {
                                                    btn_feedback(&pal)
                                                })
                                                .background(Brush::Solid(if seg.confirmed {
                                                    pal.sel_bg
                                                } else {
                                                    pal.btn_bg
                                                }))
                                                .content(btn_txt_small(
                                                    if seg.confirmed {
                                                        "✓ 已确认（点取消）"
                                                    } else {
                                                        "待核对（点确认本段）"
                                                    },
                                                    if seg.confirmed {
                                                        pal.sel_text
                                                    } else {
                                                        pal.danger_text
                                                    },
                                                ))
                                                .on_click(context.message(
                                                    AppMsg::ToggleSegConfirmed,
                                                )),
                                            Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small("中点拆分 a/b", pal.text_pri))
                                                .on_click(context.message(
                                                    AppMsg::SplitSegMidpoint,
                                                )),
                                            Button::new().resource_overrides(btn_feedback(&pal))
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt_small("图上圈段", pal.text_acc))
                                                .on_click(context.message(
                                                    AppMsg::LocateSelectedSource,
                                                )),
                                        ))
                                        .into(),
                                );
                                items.push(Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt_small(if self.seg_cred_expanded { "▾ 数据凭证" } else { "▸ 数据凭证" }, pal.text_pri))
                                    .on_click(context.message(AppMsg::ToggleSegCredExpanded)).into());
                                if self.seg_cred_expanded {
                                    items.push(TextBlock::new().text(format!(
                                        "规则版本：{}\n参数快照：{}\n更新：{}\n核实：{}",
                                        if seg.rule_version.is_empty() { "（旧数据未记录）" } else { &seg.rule_version },
                                        if seg.param_snapshot.is_empty() { "（旧数据未记录）" } else { &seg.param_snapshot },
                                        if seg.updated_at.is_empty() { "—" } else { &seg.updated_at },
                                        if seg.verified_at.is_empty() { "—" } else { &seg.verified_at },
                                    )).foreground(fg_mut.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap).into());
                                }
                                items.push(
                                    TextBlock::new()
                                        .text("改动即时进公式并落段记录：Ctrl+S 保存、Ctrl+Z 逐步撤销；重新生成按段ID回填")
                                        .foreground(fg_mut.clone())
                                        .font_size(10.5)
                                        .text_wrapping(TextWrapping::Wrap)
                                        .into(),
                                );
                            }
                            None => {
                                items.push(
                                    TextBlock::new()
                                        .text("未选中逐笔墙段行：在计算书点 W001… 行或其来源列定位到图上圈段后，在此逐段确认/扣减/拆分")
                                        .foreground(fg_mut.clone())
                                        .font_size(11.5)
                                        .text_wrapping(TextWrapping::Wrap)
                                        .into(),
                                );
                            }
                        }
                        sel_items.push(
                            round_card(
                                pal.surface_bg,
                                pal.sel_bar,
                                Thickness::uniform(7.0),
                                6.0,
                                StackPanel::new().spacing(4.0).children(items),
                            )
                            .into(),
                        );
                    }
                    // ---- 拾取墙段卡（第3批点一笔墙，选中页签）----
                    // 长度自动带出，墙高/墙厚人工填（用层高/用图示厚
                    // 带入），确认生成长×高×厚一行/已在表定位那行。
                    if self.cad_side_tab == CadSideTab::Selected {
                        if let Some(picked) = &self.picked_wall {
                            let seg = &picked.record;
                            let in_table = self.doc.rows.iter().any(|r| {
                                r.unit == "m³"
                                    && r.seg
                                        .as_ref()
                                        .is_some_and(|sg| same_wall_segment(sg, seg))
                            });
                            let mut items: Vec<View> = vec![
                                TextBlock::new().text(format!("拾取墙段 {} {}", seg.id, seg.material_label))
                                    .foreground(fg_acc.clone()).font_size(12.5).into(),
                                TextBlock::new().text(format!(
                                    "L 长度 {:.2}m（自动带出）· 图示厚 {}mm · 图层[{}]{}",
                                    seg.length_m,
                                    (seg.thickness_m * 1000.0).round() as i64,
                                    seg.layer,
                                    if picked.opening_count > 0 {
                                        format!(" · 挂载洞口{}个{:.3}m²（确认行未扣）", picked.opening_count, picked.opening_area_m2)
                                    } else {
                                        String::new()
                                    }
                                )).foreground(fg_pri.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).into(),
                                TextBlock::new().text(seg_material_basis(seg, &self.effective_assignments()))
                                    .foreground(fg_mut.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap).into(),
                            ];
                            if in_table {
                                items.push(TextBlock::new()
                                    .text("该段已在计算表中：确认将定位到那行，不重复生成")
                                    .foreground(Brush::Solid(pal.warn)).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                            }
                            items.push(Grid::new()
                                .columns([GridLength::Star(1.0), GridLength::Auto])
                                .column_spacing(4.0)
                                .children((
                                    themed_text_box(&pal)
                                        .placeholder_text("墙高 m（人工填）")
                                        .text(self.pick_wall_height_input.as_str())
                                        .on_text_changed(context.callback(msg_pick_wall_height))
                                        .grid_column(0),
                                    Button::new().resource_overrides(btn_feedback(&pal))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt_small("用层高", pal.text_pri))
                                        .on_click(context.message(AppMsg::PickWallUseStoreyHeight))
                                        .grid_column(1),
                                )).into());
                            items.push(Grid::new()
                                .columns([GridLength::Star(1.0), GridLength::Auto])
                                .column_spacing(4.0)
                                .children((
                                    themed_text_box(&pal)
                                        .placeholder_text("墙厚 mm（人工填）")
                                        .text(self.pick_wall_thickness_input.as_str())
                                        .on_text_changed(context.callback(msg_pick_wall_thickness))
                                        .grid_column(0),
                                    Button::new().resource_overrides(btn_feedback(&pal))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt_small("用图示厚", pal.text_pri))
                                        .on_click(context.message(AppMsg::PickWallUseDrawingThickness))
                                        .grid_column(1),
                                )).into());
                            items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                Button::new().resource_overrides(btn_feedback_cta(&pal))
                                    .background(Brush::Solid(pal.cta_bg))
                                    .content(btn_txt_bold(if in_table { "定位已在表行" } else { "确认生成长×高×厚" }, pal.cta_text))
                                    .on_click(context.message(AppMsg::ConfirmPickedWall)),
                                Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt("清除", pal.text_pri))
                                    .on_click(context.message(AppMsg::ClearPickedWall)),
                            )).into());
                            sel_items.push(round_card(pal.row_sel, pal.sel_bar, Thickness::uniform(7.0), 6.0,
                                StackPanel::new().spacing(4.0).children(items)).into());
                        }
                    }
                    // ---- ③ 确认入表（选中页签，编号与①选中对象②逐笔墙段顺排） ----
                    if self.cad_side_tab == CadSideTab::Selected {
                        let mut items: Vec<View> = vec![
                            TextBlock::new().text("③ 确认入表").foreground(fg_acc.clone()).font_size(12.5).into(),
                        ];
                        match &self.cad_pending {
                            Some(p) => {
                                items.push(TextBlock::new()
                                    .text(format!("待确认：{} = {} {}
来源：{}", p.name, fmt_qty(p.value, d), p.unit, p.label))
                                    .foreground(fg_pri.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap).into());
                                // beta.5 右栏显示选中墙候选材质判定依据
                                if let Some(c) = self
                                    .geo_selected
                                    .and_then(|i| self.geo_candidates.get(i))
                                    .filter(|c| c.kind == GeoKind::Wall)
                                {
                                    let (_, bucket, basis) = wall_bucket_basis(
                                        c,
                                        &self.effective_assignments(),
                                    );
                                    items.push(TextBlock::new()
                                        .text(format!("材质判定：{bucket}（依据：{basis}）"))
                                        .foreground(fg_mut.clone()).font_size(11.0)
                                        .text_wrapping(TextWrapping::Wrap).into());
                                }
                                items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                    Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("确认入表", pal.sel_text))
                                        .on_click(context.message(AppMsg::ConfirmPendingToTable)),
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("清除", pal.text_pri))
                                        .on_click(context.message(AppMsg::ClearPendingMeasure)),
                                )).into());
                            }
                            None => {
                                items.push(TextBlock::new()
                                    .text(if self.cad_measure_first.is_some() { "测长中：已取第 1 点，再点第 2 点…" } else { "暂无待确认量测" })
                                    .foreground(fg_mut.clone()).font_size(11.5).into());
                            }
                        }
                        sel_items.push(round_card(pal.surface_bg, pal.border, Thickness::uniform(7.0), 6.0,
                            StackPanel::new().spacing(3.0).children(items)).into());
                    }
                    // ---- ③ 待确认队列（待处理页签，beta.33 按类型分组整组忽略） ----
                    if self.cad_side_tab == CadSideTab::Pending {
                        let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
                        for (ui, item) in self.cad_uncertain_cache.iter().enumerate() {
                            groups.entry(item.kind.label().to_string()).or_default().push(ui);
                        }
                        let n_active: usize = groups.iter()
                            .filter(|(k, _)| !self.pending_ignored_groups.contains(*k))
                            .map(|(_, v)| v.len()).sum();
                        let mut items: Vec<View> = vec![
                            TextBlock::new().text(format!("③ 待确认队列（待处理 {n_active} 条 / 共 {} 条）", self.cad_uncertain_cache.len()))
                                .foreground(fg_acc.clone()).font_size(12.5).into(),
                        ];
                        if self.cad_uncertain_cache.is_empty() {
                            items.push(TextBlock::new().text("无待确认项 ✓").foreground(fg_mut.clone()).font_size(11.5).into());
                        }
                        for (kind_label, idxs) in groups {
                            let ignored = self.pending_ignored_groups.contains(&kind_label);
                            items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                TextBlock::new().text(format!("【{kind_label}】{} 条{}", idxs.len(), if ignored { "（已忽略）" } else { "" }))
                                    .foreground(if ignored { fg_mut.clone() } else { fg_acc.clone() }).font_size(12.0).vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt_small(if ignored { "恢复" } else { "整组忽略" }, pal.text_pri))
                                    .on_click(context.message(AppMsg::TogglePendingGroupIgnored(kind_label.clone()))),
                            )).into());
                            if !ignored {
                                for &ui in idxs.iter().take(20) {
                                    let item = &self.cad_uncertain_cache[ui];
                                    items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                        TextBlock::new().text(item.message.clone())
                                            .foreground(if item.severity == gcsp_cad::UncertainSeverity::Warning { Brush::Solid(pal.warn) } else { fg_pri.clone() })
                                            .font_size(11.0).text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center),
                                        Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("定位", pal.text_acc))
                                            .on_click(context.message(AppMsg::FocusUncertain(ui))),
                                    )).into());
                                }
                                if idxs.len() > 20 {
                                    items.push(TextBlock::new().text(format!("（该组共 {} 条，只显示前 20 条）", idxs.len()))
                                        .foreground(fg_mut.clone()).font_size(11.0).into());
                                }
                            }
                        }
                        pending_items.push(round_card(pal.surface_bg, pal.border, Thickness::uniform(7.0), 6.0,
                            StackPanel::new().spacing(3.0).children(items)).into());
                    }
                    // ---- 图纸集（楼栋/楼层/专业/图号/版本可编辑，图层页签） ----
                    if self.cad_side_tab == CadSideTab::Layers {
                        let mut items: Vec<View> = vec![
                            TextBlock::new().text(format!("图纸集（{} 张）", self.doc.drawings.len()))
                                .foreground(fg_acc.clone()).font_size(12.5).into(),
                        ];
                        for (di, drw) in self.doc.drawings.iter().enumerate() {
                            let active = self.active_drawing_idx == Some(di);
                            items.push(Button::new().resource_overrides(btn_feedback(&pal)).horizontal_alignment(HorizontalAlignment::Stretch)
                                .background(Brush::Solid(if active { pal.btn_active_bg } else { pal.btn_bg }))
                                .content(btn_txt_small(&format!("[{}] {}", drw.id, drw.meta_label()), if active { pal.sel_text } else { pal.text_pri }))
                                .on_click(context.message(AppMsg::SelectSavedDrawing(di))).into());
                            if active {
                                items.push(Grid::new().columns([GridLength::Pixel(44.0), GridLength::Star(1.0)]).column_spacing(4.0).children((
                                    TextBlock::new().text("楼栋").foreground(fg_mut.clone()).font_size(11.0).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                                    themed_text_box(&pal).placeholder_text("如 1#楼").text(drw.building.as_str()).on_text_changed(context.callback(msg_meta0)).grid_column(1),
                                )).into());
                                items.push(Grid::new().columns([GridLength::Pixel(44.0), GridLength::Star(1.0)]).column_spacing(4.0).children((
                                    TextBlock::new().text("楼层").foreground(fg_mut.clone()).font_size(11.0).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                                    themed_text_box(&pal).placeholder_text("如 一层/B1").text(drw.floor.as_str()).on_text_changed(context.callback(msg_meta1)).grid_column(1),
                                )).into());
                                items.push(Grid::new().columns([GridLength::Pixel(44.0), GridLength::Star(1.0)]).column_spacing(4.0).children((
                                    TextBlock::new().text("专业").foreground(fg_mut.clone()).font_size(11.0).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                                    themed_text_box(&pal).placeholder_text("如 建筑/结构").text(drw.discipline.as_str()).on_text_changed(context.callback(msg_meta2)).grid_column(1),
                                )).into());
                                items.push(Grid::new().columns([GridLength::Pixel(44.0), GridLength::Star(1.0)]).column_spacing(4.0).children((
                                    TextBlock::new().text("图号").foreground(fg_mut.clone()).font_size(11.0).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                                    themed_text_box(&pal).placeholder_text("如 建施-101").text(drw.sheet_no.as_str()).on_text_changed(context.callback(msg_meta3)).grid_column(1),
                                )).into());
                                items.push(Grid::new().columns([GridLength::Pixel(44.0), GridLength::Star(1.0)]).column_spacing(4.0).children((
                                    TextBlock::new().text("版本").foreground(fg_mut.clone()).font_size(11.0).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                                    themed_text_box(&pal).placeholder_text("如 A/第2版").text(drw.revision.as_str()).on_text_changed(context.callback(msg_meta4)).grid_column(1),
                                )).into());
                            }
                        }
                        drawings_items.push(round_card(pal.surface_bg, pal.border, Thickness::uniform(7.0), 6.0,
                            StackPanel::new().spacing(3.0).children(items)).into());
                    }
                    if self.cad_side_tab == CadSideTab::Layers {
                        layer_list_items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                            Button::new().resource_overrides(if self.show_mapping { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if self.show_mapping { pal.btn_active_bg } else { pal.btn_bg }))
                                .content(btn_txt_small(&format!("映射模板（{} 条）▸", self.doc.mappings.len()), if self.show_mapping { pal.sel_text } else { pal.text_pri }))
                                .on_click(context.message(AppMsg::ToggleMappingPanel)),
                            Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt_small("按映射批量生成", pal.sel_text))
                                .on_click(context.message(AppMsg::ApplyMappings)),
                        )).into());
                    }
                    // ---- 重导差异报告（待处理页签） ----
                    if self.cad_side_tab == CadSideTab::Pending && !self.diff_report.is_empty() {
                        let mut items: Vec<View> = vec![
                            TextBlock::new().text(format!("重导差异（{} 条变化，{} 条待人工确认）", self.diff_report.len(), self.diff_held.len()))
                                .foreground(Brush::Solid(pal.warn)).font_size(12.5).into(),
                        ];
                        for diff in self.diff_report.iter().take(50) {
                            let old_s = diff.old_value.map(|v| fmt_qty(v, d)).unwrap_or_else(|| "—".into());
                            let new_s = diff.new_value.map(|v| fmt_qty(v, d)).unwrap_or_else(|| "—".into());
                            let delta_s = match (diff.delta, diff.delta_percent) {
                                (Some(dv), Some(pct)) => format!("差额 {dv:+.*}（{pct:+.1}%）", d as usize),
                                (Some(dv), None) => format!("差额 {dv:+.*}", d as usize),
                                _ => String::new(),
                            };
                            let affected = if diff.affected_rows.is_empty() {
                                String::new()
                            } else {
                                format!("；影响行：{}", diff.affected_rows.iter()
                                    .map(|r| format!("第{}行「{}」{}", r.row_index + 1, r.name,
                                        if r.requires_manual_confirm { "⚠人工覆盖/锁定" } else { "" }))
                                    .collect::<Vec<_>>().join("、"))
                            };
                            items.push(TextBlock::new()
                                .text(format!("[{}] {}：旧 {} → 新 {} {}{}", diff.kind.label(), diff.label, old_s, new_s, delta_s, affected))
                                .foreground(fg_pri.clone()).font_size(11.0).text_wrapping(TextWrapping::Wrap).into());
                        }
                        items.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                            Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt_small("确认应用待确认新值", pal.sel_text))
                                .on_click(context.message(AppMsg::ApplyHeldDiff)),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("关闭报告(保留旧值)", pal.text_pri))
                                .on_click(context.message(AppMsg::DismissDiffReport)),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("导出差异报告 Excel", pal.text_pri))
                                .on_click(context.message(AppMsg::ExportDiffReport)),
                        )).into());
                        pending_items.push(round_card(pal.grp1_bg, pal.warn, Thickness::uniform(7.0), 6.0,
                            StackPanel::new().spacing(3.0).children(items)).into());
                    }
                    // 图层列表按构件类别分组（图层页签）：墙体 -> 柱子 -> 梁 -> 门窗 -> 轴线 -> 标注 -> 其他
                    if self.cad_side_tab == CadSideTab::Layers {
                    let mut grouped_layers: Vec<(&String, &gcsp_cad::LayerStat)> = cad.layers.iter()
                        .filter(|(lname, _)| self.cad_category_filter
                            .map(|f| classify_layer_category(lname) == f).unwrap_or(true))
                        .filter(|(lname, _)| self.cad_search.trim().is_empty()
                            || lname.to_lowercase().contains(&self.cad_search.trim().to_lowercase())
                            || short_layer_name(lname).to_lowercase().contains(&self.cad_search.trim().to_lowercase()))
                        .collect();
                    grouped_layers.sort_by(|a, b| {
                        classify_layer_category(a.0).cmp(&classify_layer_category(b.0))
                            .then_with(|| a.0.cmp(b.0))
                    });
                    let mut last_cat: Option<ComponentCategory> = None;
                    // beta.26 图层列表全局行预算：真图 67 层/1009 环
                    // 全量控件进非虚拟化 StackPanel 每帧布局是掉帧
                    // 主因；环行+图块行合计封顶 120，超出提示分幅/
                    // 筛选后查看（图层卡本身保留，显隐/定位不受影响）
                    let mut layer_row_budget: usize = 120;
                    for (lname, stat) in grouped_layers {
                        let cat = classify_layer_category(lname);
                        if last_cat != Some(cat) {
                            last_cat = Some(cat);
                            let cnt = cad.layers.keys().filter(|k| classify_layer_category(k) == cat).count();
                            layer_list_items.push(TextBlock::new()
                                .text(format!("【{}】{} 个图层", cat.label(), cnt))
                                .foreground(fg_acc.clone()).font_size(12.5).into());
                        }
                        let is_q = stat.semantic == LayerSemantic::Quantifiable;
                        let is_hl = self.cad_highlight_layer.as_deref() == Some(lname.as_str());
                        let len_m = stat.total_length_raw * scale;
                        // v1.2.0 P0-5 两行式：短图层名，完整名进选中详情
                        let short_name = short_layer_name(lname);
                        let row1: Vec<View> = vec![
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt(if stat.visible { "显示" } else { "隐藏" }, pal.text_pri)).on_click(context.message(AppMsg::ToggleCadLayerVisible(lname.clone()))).grid_column(0).into(),
                            TextBlock::new().text(if is_q { format!("[{short_name}] {} ({}图元)", cat.label(), stat.entity_count) } else { format!("[{short_name}] (文字/辅助，已默认排除)") }).foreground(if is_q { fg_pri.clone() } else { fg_mut.clone() }).font_size(12.0).text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center).grid_column(1).into(),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt(if is_q { "忽略" } else { "启用" }, pal.text_mut)).on_click(context.message(AppMsg::ToggleCadLayerSemantic(lname.clone()))).grid_column(2).into(),
                            Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("定位", pal.text_pri)).on_click(context.message(AppMsg::FocusCadLayer(lname.clone()))).grid_column(3).into(),
                        ];
                        let mut row2: Vec<View> = Vec::new();
                        if is_q && len_m > 1e-4 && !cat.is_wall() {
                            row2.push(Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt(&format!("+长度({}m)", fmt_qty(len_m, d)), pal.sel_text)).on_click(context.message(AppMsg::ImportCadLayerLength(lname.clone()))).into());
                        }
                        if is_q {
                            row2.push(Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt_small("存映射", pal.text_pri)).on_click(context.message(AppMsg::SaveLayerAsMapping(lname.clone()))).into());
                        }
                        if short_name != lname.as_str() {
                            row2.push(TextBlock::new().text(format!("完整名：{lname}")).foreground(fg_mut.clone()).font_size(10.5).text_wrapping(TextWrapping::Wrap).vertical_alignment(VerticalAlignment::Center).into());
                        }
                        let mut lc: Vec<View> = vec![
                            Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto, GridLength::Auto]).column_spacing(4.0).children(row1).into(),
                            StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children(row2).into(),
                        ];
                        if is_q {
                            // beta.30 B2 闭合环按图层折叠默认收起，选中环所在层自动展开
                            let sel_in_layer = self.cad_selected_region.as_ref().map(|(l, _)| l == lname).unwrap_or(false);
                            let regions_open = sel_in_layer
                                || self.expanded_region_layers.contains(&(self.active_drawing_id(), lname.clone()));
                            if !stat.closed_regions.is_empty() {
                                lc.push(Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt_small(&format!("{} 闭合环 {} 个", if regions_open { "▾" } else { "▸" }, stat.closed_regions.len()), pal.text_pri))
                                    .on_click(context.message(AppMsg::ToggleLayerRegions(lname.clone()))).into());
                            }
                            let region_take = if regions_open { layer_row_budget.min(30) } else { 0 };
                            let region_shown = stat.closed_regions.len().min(region_take);
                            for (ri, reg) in stat.closed_regions.iter().take(region_take).enumerate() {
                                layer_row_budget = layer_row_budget.saturating_sub(1);
                                let (a, p) = (reg.area_raw * scale * scale, reg.perimeter_raw * scale);
                                let gno = region_global_number(cad, lname, ri).unwrap_or(ri + 1);
                                let is_sel = self.cad_selected_region.as_ref()
                                    .map(|(l, i)| l == lname && *i == ri).unwrap_or(false);
                                lc.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                                    TextBlock::new().text(format!("{}{} #{}: {}m² (周{:.2}m)", if is_sel { "▶" } else { "" }, cat.label(), gno, fmt_qty(a, d), p)).foreground(if is_sel { fg_acc.clone() } else { fg_pri.clone() }).font_size(11.5).vertical_alignment(VerticalAlignment::Center),
                                    Button::new().resource_overrides(if is_sel { btn_feedback_sel(&pal) } else { btn_feedback(&pal) }).background(Brush::Solid(if is_sel { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt("定位", if is_sel { pal.sel_text } else { pal.text_pri })).on_click(context.message(AppMsg::FocusCadRegion(lname.clone(), ri))),
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("+面积", pal.text_pri)).on_click(context.message(AppMsg::ImportCadClosedRegion(lname.clone(), ri, false))),
                                    Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("+房间地面/踢脚/墙面", pal.text_pri)).on_click(context.message(AppMsg::ImportCadClosedRegion(lname.clone(), ri, true))),
                                )).into());
                            }
                            if regions_open && stat.closed_regions.len() > region_shown {
                                lc.push(TextBlock::new().text(format!("（闭合环已显示 {region_shown}/共 {} 个，每层最多 30 且全局封顶；其余可在图纸上点击徽章选中，或分幅后查看）", stat.closed_regions.len())).foreground(fg_mut.clone()).font_size(11.0).into());
                            }
                            let unmapped_n = self.cad_block_counts_cache.iter().filter(|b| &b.layer == lname && is_unmapped_block_name(&b.name)).count();
                            if unmapped_n > 0 {
                                lc.push(Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt_small(&format!("{} 未映射图块 ({unmapped_n})", if self.show_unmapped_blocks {"▾"} else {"▸"}), pal.text_mut))
                                    .on_click(context.message(AppMsg::ToggleUnmappedBlocks)).into());
                            }
                            for bc in self.cad_block_counts_cache.iter().filter(|b| &b.layer == lname && (self.show_unmapped_blocks || !is_unmapped_block_name(&b.name))).take(layer_row_budget.min(20)) {
                                layer_row_budget = layer_row_budget.saturating_sub(1);
                                let bname = bc.name.clone();
                                lc.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                                    TextBlock::new().text(if bc.excluded > 0 {
                                        format!("图块 [{}] × {}（总 {}，排除 {}）", bc.name, bc.count, bc.total, bc.excluded)
                                    } else {
                                        format!("图块 [{}] × {}", bc.name, bc.count)
                                    }).foreground(fg_mut.clone()).font_size(11.5).vertical_alignment(VerticalAlignment::Center),
                                    Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("+计数入表", pal.sel_text)).on_click(context.message(AppMsg::ImportCadBlockCount(lname.clone(), bname))),
                                )).into());
                            }
                        }
                        layer_list_items.push(round_card(if is_hl { pal.row_sel } else if is_q { pal.surface_bg } else { pal.grp2_bg }, if is_hl { pal.sel_bar } else { pal.border }, Thickness::uniform(7.0), 6.0, StackPanel::new().spacing(4.0).children(lc)).into());
                    }

                    }
                    // 页签栏（固定右栏顶部，不随内容滚动）+ 当前页签区块
                    let extract_items: Vec<View> = match self.cad_side_tab {
                        CadSideTab::Layers => {
                            // beta.30 B2 图层列表置顶（指认卡打开时在最上，
                            // 其后图层列表，图纸集最后）
                            let mut v = layer_items;
                            v.extend(layer_list_items);
                            v.extend(drawings_items);
                            v
                        }
                        CadSideTab::Selected => sel_items,
                        CadSideTab::Results => {
                            if result_items.is_empty() {
                                vec![round_card(pal.surface_bg, pal.border, Thickness::uniform(7.0), 6.0,
                                    StackPanel::new().spacing(5.0).children((
                                        TextBlock::new().text("暂无识别结果：先指认图层，再几何识别/钢筋平法识别，勾选核对后确认生成").foreground(fg_mut.clone()).font_size(11.5).text_wrapping(TextWrapping::Wrap),
                                        StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                                            Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("几何识别", pal.sel_text)).on_click(context.message(AppMsg::ScanGeometry)),
                                            Button::new().resource_overrides(btn_feedback_sel(&pal)).background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("钢筋平法识别", pal.sel_text)).on_click(context.message(AppMsg::ScanRebarAnnotations)),
                                        )),
                                    ))).into()]
                            } else {
                                result_items
                            }
                        }
                        CadSideTab::Pending => pending_items,
                    };
                    let side_tab_bar: View = {
                        let active_id = self.active_drawing_id();
                        let n_results = (if self.geo_scanned_for.as_deref() == Some(active_id.as_str()) { self.geo_candidates.len() } else { 0 })
                            + (if self.rebar_scanned_for.as_deref() == Some(active_id.as_str()) { self.rebar_annotations.len() } else { 0 });
                        let n_pending = self.cad_uncertain_cache.iter().filter(|it| !self.pending_ignored_groups.contains(it.kind.label())).count() + self.diff_held.len();
                        let mut btns: Vec<View> = Vec::new();
                        for t in [CadSideTab::Layers, CadSideTab::Selected, CadSideTab::Results, CadSideTab::Pending] {
                            let active = self.cad_side_tab == t;
                            let label = match t {
                                CadSideTab::Selected if self.cad_pending.is_some() => "选中●".to_string(),
                                CadSideTab::Results if n_results > 0 => format!("识别结果({n_results})"),
                                CadSideTab::Pending if n_pending > 0 => format!("待处理({n_pending})"),
                                _ => t.label().to_string(),
                            };
                            btns.push(Button::new().resource_overrides(if active { btn_feedback_sel(&pal) } else { btn_feedback(&pal) })
                                .background(Brush::Solid(if active { pal.sel_bg } else { pal.btn_bg }))
                                .content(btn_txt(&label, if active { pal.sel_text } else { pal.text_pri }))
                                .on_click(context.message(AppMsg::SetCadSideTab(t)))
                                .into());
                        }
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children(btns).into()
                    };
                    let extract_panel = round_stretch(pal.sidebar_bg, pal.border, Thickness::uniform(6.0), 8.0,
                        Grid::new().rows([GridLength::Auto, GridLength::Star(1.0)]).row_spacing(5.0).children((
                            side_tab_bar,
                            ScrollViewer::new().content(StackPanel::new().spacing(5.0).children(extract_items)).grid_row(1),
                        ))).grid_column(2);
                    // 第3批：左步骤图幅 / 中画布（条件横幅在画布
                    // 上方）/ 右墙段卡
                    let cad_center = Grid::new()
                        .rows([GridLength::Auto, GridLength::Star(1.0)])
                        .row_spacing(6.0)
                        .children((cad_center_top, canvas_box.grid_row(1)))
                        .grid_column(1);
                    Grid::new()
                        .columns([
                            GridLength::Pixel(self.cad_left_rail_w()),
                            GridLength::Star(if narrow { 2.3 } else { 1.9 }),
                            GridLength::Star(1.0),
                        ])
                        .column_spacing(6.0)
                        .children((cad_left_panel, cad_center, extract_panel))
                } else {
                    round_card(
                        pal.surface_bg, pal.border, Thickness::uniform(32.0), 10.0,
                        // 第3批起步页：居中三入口，步骤说明一行
                        StackPanel::new().spacing(14.0)
                            .horizontal_alignment(HorizontalAlignment::Center)
                            .vertical_alignment(VerticalAlignment::Center)
                            .children((
                            scan_banner,
                            TextBlock::new().text("图纸算量").foreground(fg_pri.clone()).font_size(20.0)
                                .horizontal_alignment(HorizontalAlignment::Center),
                            TextBlock::new().text("导入图纸 → 框分幅 → 指认图层 → 填层高 → 识别核对 → 自动算量（点一笔墙可逐段拾取）")
                                .foreground(fg_mut.clone()).font_size(13.0)
                                .horizontal_alignment(HorizontalAlignment::Center),
                            StackPanel::new().orientation(Orientation::Horizontal).spacing(10.0)
                                .horizontal_alignment(HorizontalAlignment::Center)
                                .children((
                                Button::new().resource_overrides(btn_feedback_cta(&pal)).background(Brush::Solid(pal.cta_bg)).padding(Thickness::new(18.0, 10.0, 18.0, 10.0)).content(btn_txt_bold("导入图纸", pal.cta_text)).on_click(context.message(AppMsg::PickImportCad)),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(18.0, 10.0, 18.0, 10.0)).content(btn_txt("批量导入", pal.text_pri)).on_click(context.message(AppMsg::PickImportCadBatch)),
                                Button::new().resource_overrides(btn_feedback(&pal)).background(Brush::Solid(pal.btn_bg)).padding(Thickness::new(18.0, 10.0, 18.0, 10.0)).content(btn_txt("示例图纸", pal.text_pri)).on_click(context.message(AppMsg::LoadDemoCad)),
                            )),
                            TextBlock::new().text("支持 DWG / DXF / 矢量 PDF；扫描 PDF 走手动量测（两点校准+描面积）")
                                .foreground(fg_mut.clone()).font_size(11.5)
                                .horizontal_alignment(HorizontalAlignment::Center),
                        )),
                    )
                }
            }
        }.grid_column(2);

        // 4. 右侧：参数化公式模板库
        let wizard_panel: View = if eff_show_wizard {
            // v1.2.0: 专业按钮改 2x2 + 小内边距/小字号，避免窄栏文字重叠裁切
            let spec_btn = |spec: Specialty, label: &str, col: i32, row: i32| {
                Button::new()
                    .resource_overrides(btn_feedback_list(&pal, self.wizard_spec == spec))
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .padding(Thickness::new(4.0, 4.0, 4.0, 4.0))
                    .background(Brush::Solid(if self.wizard_spec == spec {
                        pal.sel_bg
                    } else {
                        pal.surface_bg
                    }))
                    .content(btn_txt_small(
                        label,
                        if self.wizard_spec == spec {
                            pal.sel_text
                        } else {
                            pal.text_pri
                        },
                    ))
                    .on_click(context.message(AppMsg::SelectWizardSpec(spec)))
                    .grid_column(col)
                    .grid_row(row)
            };
            let spec_tabs = Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Star(1.0)])
                .rows([GridLength::Auto, GridLength::Auto])
                .column_spacing(4.0)
                .row_spacing(4.0)
                .children((
                    spec_btn(Specialty::Civil, "土建", 0, 0),
                    spec_btn(Specialty::Mep, "水电", 1, 0),
                    spec_btn(Specialty::Decoration, "装修", 0, 1),
                    spec_btn(Specialty::Rebar, "钢筋", 1, 1),
                ));
            let kinds_btns: Vec<View> = WizardKind::for_specialty(self.wizard_spec)
                .into_iter()
                .map(|k| {
                    Button::new()
                        .resource_overrides(btn_feedback_list(&pal, self.wizard_kind == k))
                        .horizontal_alignment(HorizontalAlignment::Stretch)
                        .background(Brush::Solid(if self.wizard_kind == k {
                            pal.sel_bg
                        } else {
                            pal.surface_bg
                        }))
                        .content(btn_txt(
                            k.title(),
                            if self.wizard_kind == k {
                                pal.sel_text
                            } else {
                                pal.text_pri
                            },
                        ))
                        .on_click(context.message(AppMsg::SelectWizard(k)))
                        .into()
                })
                .collect();
            let fields = self.wizard_kind.fields();
            let usage_tip: View = if self.template_help_open {
                round_card(pal.surface_bg, pal.border, Thickness::new(8.0, 6.0, 8.0, 6.0), 6.0, TextBlock::new().text("使用说明：\n1. 选上方专业与构件公式模板；\n2. 填入尺寸后上方实时预览结果；\n3. 先在主表选中目标分部行；\n4. 点击下方按钮生成带[注释]算式入表。").foreground(fg_mut.clone()).text_wrapping(TextWrapping::Wrap).font_size(11.0)).into()
            } else {
                Grid::new().into()
            };
            // 结果条固定在确认按钮上方（不随正文滚动）：左名称
            // 右大号数值，多行结果逐行左/右对齐
            let result_bar: View = {
                let mut rows: Vec<View> = Vec::new();
                for line in self.wizard_preview.lines() {
                    let line = line.trim().trim_start_matches('•').trim();
                    let (name, value) = match line.rsplit_once(" = ") {
                        Some((n, v)) => (n.trim().to_string(), v.trim().to_string()),
                        None => (line.to_string(), String::new()),
                    };
                    rows.push(
                        Grid::new()
                            .columns([GridLength::Star(1.0), GridLength::Auto])
                            .column_spacing(8.0)
                            .children((
                                TextBlock::new()
                                    .text(name)
                                    .foreground(fg_pri.clone())
                                    .font_size(12.0)
                                    .text_wrapping(TextWrapping::Wrap)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(0),
                                TextBlock::new()
                                    .text(value)
                                    .foreground(Brush::Solid(pal.sel_text))
                                    .font_size(16.0)
                                    .font_weight(FontWeight::BOLD)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(1),
                            ))
                            .into(),
                    );
                }
                if rows.is_empty() {
                    rows.push(
                        TextBlock::new()
                            .text("结果 —")
                            .foreground(fg_mut.clone())
                            .font_size(12.0)
                            .into(),
                    );
                }
                round_card(
                    pal.sel_bg,
                    pal.sel_border,
                    Thickness::new(10.0, 6.0, 10.0, 6.0),
                    6.0,
                    StackPanel::new().spacing(2.0).children(rows),
                )
                .into()
            };
            let wizard_target_ok = self.target_division().is_some();
            round_stretch(
                pal.surface_bg,
                pal.border,
                Thickness::uniform(10.0),
                8.0,
                Grid::new()
                    .rows([
                        GridLength::Auto,
                        GridLength::Star(1.0),
                        GridLength::Auto,
                        GridLength::Auto,
                        GridLength::Auto,
                    ])
                    .row_spacing(6.0)
                    .children((
                        StackPanel::new().spacing(5.0).grid_row(0).children((
                            Grid::new()
                                .columns([
                                    GridLength::Star(1.0),
                                    GridLength::Auto,
                                    GridLength::Auto,
                                ])
                                .column_spacing(8.0)
                                .children((
                                    TextBlock::new()
                                        .text("参数化公式模板")
                                        .foreground(fg_pri.clone())
                                        .font_size(13.0)
                                        .font_weight(FontWeight::SEMI_BOLD)
                                        .text_wrapping(TextWrapping::NoWrap)
                                        .text_trimming(TextTrimming::CharacterEllipsis)
                                        .max_lines(1)
                                        .vertical_alignment(VerticalAlignment::Center)
                                        .grid_column(0),
                                    Button::new()
                                        .resource_overrides(btn_feedback(&pal))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt_small("？", pal.text_pri))
                                        .on_click(context.message(AppMsg::ToggleTemplateHelp))
                                        .grid_column(1),
                                    Button::new()
                                        .resource_overrides(btn_feedback(&pal))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt_small("✕", pal.text_pri))
                                        .on_click(context.message(AppMsg::ToggleWizardPanel))
                                        .grid_column(2),
                                )),
                            // beta.5 目标分部去按钮化信息条：已选浅灰
                            // 底 #F1F5F9 + 左 3px 蓝竖条 #2563EB +
                            // #334155 字「将添加到：X」；未选琥珀
                            // #FFFBEB + 左 3px 琥珀竖条 #F59E0B +
                            // #B45309 字，确认按钮禁用（见抽屉底部
                            // wizard_target_ok）。深色对应。纯信息
                            // 展示，无点击。
                            {
                                let target = self.target_division();
                                Grid::new().children((
                                    Border::new()
                                        .background(Brush::Solid(if target.is_some() {
                                            pal.info_bg
                                        } else {
                                            pal.amber_bg
                                        }))
                                        .border_brush(Brush::Solid(if target.is_some() {
                                            pal.info_bar
                                        } else {
                                            pal.amber_border
                                        }))
                                        .border_thickness(Thickness::new(3.0, 0.0, 0.0, 0.0)),
                                    TextBlock::new()
                                        .text(match &target {
                                            Some(name) => {
                                                format!("将添加到：{name}")
                                            }
                                            None => {
                                                "未选中目标分部：请先在计算书选中分部行".to_string()
                                            }
                                        })
                                        .foreground(Brush::Solid(if target.is_some() {
                                            pal.info_text
                                        } else {
                                            pal.amber_text
                                        }))
                                        .font_size(12.0)
                                        .text_wrapping(TextWrapping::Wrap)
                                        .margin(Thickness::new(11.0, 5.0, 8.0, 5.0)),
                                ))
                            },
                            spec_tabs,
                            StackPanel::new().spacing(3.0).children(kinds_btns),
                        )),
                        ScrollViewer::new().grid_row(1).content(
                            // 右预留 14 给覆盖式滚动条，内容右缘不被遮挡
                            StackPanel::new()
                                .spacing(5.0)
                                .margin(Thickness::new(0.0, 0.0, 14.0, 0.0))
                                .children({
                                    // v1.2.1 抽屉正文（说明/参数字段/预览/自定义
                                    // 模板）整体滚动，标题与确认按钮固定可见。
                                    let mut items: Vec<View> = vec![
                                        TextBlock::new()
                                            .text(self.wizard_kind.desc())
                                            .text_wrapping(TextWrapping::Wrap)
                                            .foreground(fg_mut.clone())
                                            .font_size(11.0)
                                            .into(),
                                        {
                                            let meta = self.wizard_kind.metadata();
                                            TextBlock::new()
                                                .text(format!(
                                                    "适用范围：{}\n前提假设：{}\n模板版本：v{}",
                                                    meta.scope,
                                                    meta.assumptions.join("；"),
                                                    meta.version
                                                ))
                                                .text_wrapping(TextWrapping::Wrap)
                                                .foreground(fg_mut.clone())
                                                .font_size(10.5)
                                        }
                                        .into(),
                                        // 参数左标签右输入同行（不再上下堆叠）
                                        StackPanel::new()
                                            .spacing(4.0)
                                            .children((
                                                Grid::new()
                                                    .columns([
                                                        GridLength::Pixel(112.0),
                                                        GridLength::Star(1.0),
                                                    ])
                                                    .column_spacing(8.0)
                                                    .children((
                                                        TextBlock::new()
                                                            .text(fields[0].0)
                                                            .foreground(fg_mut.clone())
                                                            .font_size(11.5)
                                                            .text_wrapping(TextWrapping::Wrap)
                                                            .vertical_alignment(
                                                                VerticalAlignment::Center,
                                                            )
                                                            .grid_column(0),
                                                        themed_text_box(&pal)
                                                            .text(self.wizard_vals[0].as_str())
                                                            .on_text_changed(
                                                                context.callback(msg_wiz0),
                                                            )
                                                            .grid_column(1),
                                                    )),
                                                Grid::new()
                                                    .columns([
                                                        GridLength::Pixel(112.0),
                                                        GridLength::Star(1.0),
                                                    ])
                                                    .column_spacing(8.0)
                                                    .children((
                                                        TextBlock::new()
                                                            .text(fields[1].0)
                                                            .foreground(fg_mut.clone())
                                                            .font_size(11.5)
                                                            .text_wrapping(TextWrapping::Wrap)
                                                            .vertical_alignment(
                                                                VerticalAlignment::Center,
                                                            )
                                                            .grid_column(0),
                                                        themed_text_box(&pal)
                                                            .text(self.wizard_vals[1].as_str())
                                                            .on_text_changed(
                                                                context.callback(msg_wiz1),
                                                            )
                                                            .grid_column(1),
                                                    )),
                                                Grid::new()
                                                    .columns([
                                                        GridLength::Pixel(112.0),
                                                        GridLength::Star(1.0),
                                                    ])
                                                    .column_spacing(8.0)
                                                    .children((
                                                        TextBlock::new()
                                                            .text(fields[2].0)
                                                            .foreground(fg_mut.clone())
                                                            .font_size(11.5)
                                                            .text_wrapping(TextWrapping::Wrap)
                                                            .vertical_alignment(
                                                                VerticalAlignment::Center,
                                                            )
                                                            .grid_column(0),
                                                        themed_text_box(&pal)
                                                            .text(self.wizard_vals[2].as_str())
                                                            .on_text_changed(
                                                                context.callback(msg_wiz2),
                                                            )
                                                            .grid_column(1),
                                                    )),
                                                Grid::new()
                                                    .columns([
                                                        GridLength::Pixel(112.0),
                                                        GridLength::Star(1.0),
                                                    ])
                                                    .column_spacing(8.0)
                                                    .children((
                                                        TextBlock::new()
                                                            .text(fields[3].0)
                                                            .foreground(fg_mut.clone())
                                                            .font_size(11.5)
                                                            .text_wrapping(TextWrapping::Wrap)
                                                            .vertical_alignment(
                                                                VerticalAlignment::Center,
                                                            )
                                                            .grid_column(0),
                                                        themed_text_box(&pal)
                                                            .text(self.wizard_vals[3].as_str())
                                                            .on_text_changed(
                                                                context.callback(msg_wiz3),
                                                            )
                                                            .grid_column(1),
                                                    )),
                                                Grid::new()
                                                    .columns([
                                                        GridLength::Pixel(112.0),
                                                        GridLength::Star(1.0),
                                                    ])
                                                    .column_spacing(8.0)
                                                    .children((
                                                        TextBlock::new()
                                                            .text(fields[4].0)
                                                            .foreground(fg_mut.clone())
                                                            .font_size(11.5)
                                                            .text_wrapping(TextWrapping::Wrap)
                                                            .vertical_alignment(
                                                                VerticalAlignment::Center,
                                                            )
                                                            .grid_column(0),
                                                        themed_text_box(&pal)
                                                            .text(self.wizard_vals[4].as_str())
                                                            .on_text_changed(
                                                                context.callback(msg_wiz4),
                                                            )
                                                            .grid_column(1),
                                                    )),
                                            ))
                                            .into(),
                                        TextBlock::new()
                                            .text(format!(
                                                "自定义模板（{} 个）",
                                                self.doc.custom_templates.len()
                                            ))
                                            .foreground(fg_pri.clone())
                                            .font_size(12.0)
                                            .into(),
                                    ];
                                    if self.doc.custom_templates.is_empty() {
                                        items.push(
                                            TextBlock::new()
                                                .text("暂无：在计算书选中明细行后点「保存为模板」")
                                                .foreground(fg_mut.clone())
                                                .font_size(11.0)
                                                .text_wrapping(TextWrapping::Wrap)
                                                .into(),
                                        );
                                    }
                                    for (ti, tpl) in self.doc.custom_templates.iter().enumerate() {
                                        let meta = tpl.metadata();
                                        // beta.4 自定义模板参数化编辑：名称/公式({参数}占位)/单位/范围/版本 + 参数表
                                        let mut rows: Vec<View> = vec![
                                            Grid::new()
                                                .columns([GridLength::Star(1.0), GridLength::Auto])
                                                .column_spacing(4.0)
                                                .children((
                                                    Button::new()
                                                        .resource_overrides(btn_feedback_sel(&pal))
                                                        .horizontal_alignment(
                                                            HorizontalAlignment::Stretch,
                                                        )
                                                        .background(Brush::Solid(pal.sel_bg))
                                                        .content(btn_txt_small(
                                                            &format!(
                                                                "应用「{}」v{}",
                                                                tpl.name, meta.version
                                                            ),
                                                            pal.text_acc,
                                                        ))
                                                        .on_click(context.message(
                                                            AppMsg::ApplyCustomTemplate(ti),
                                                        ))
                                                        .grid_column(0),
                                                    Button::new()
                                                        .resource_overrides(btn_feedback_danger(
                                                            &pal,
                                                        ))
                                                        .background(Brush::Solid(pal.btn_bg))
                                                        .content(btn_txt_small(
                                                            "删除模板",
                                                            pal.text_pri,
                                                        ))
                                                        .on_click(context.message(
                                                            AppMsg::DeleteCustomTemplate(ti),
                                                        ))
                                                        .grid_column(1),
                                                ))
                                                .into(),
                                            themed_text_box(&pal)
                                                .placeholder_text("模板名称")
                                                .text(tpl.name.as_str())
                                                .on_text_changed(context.callback(
                                                    move |t: Rc<str>| {
                                                        AppMsg::EditCustomTemplateField(
                                                            ti,
                                                            0,
                                                            t.to_string(),
                                                        )
                                                    },
                                                ))
                                                .into(),
                                            themed_text_box(&pal)
                                                .placeholder_text("公式，如 {长}*{宽}*{高}")
                                                .text(tpl.formula_template.as_str())
                                                .on_text_changed(context.callback(
                                                    move |t: Rc<str>| {
                                                        AppMsg::EditCustomTemplateField(
                                                            ti,
                                                            1,
                                                            t.to_string(),
                                                        )
                                                    },
                                                ))
                                                .into(),
                                            Grid::new()
                                                .columns([
                                                    GridLength::Star(1.0),
                                                    GridLength::Star(1.0),
                                                ])
                                                .column_spacing(4.0)
                                                .children((
                                                    themed_text_box(&pal)
                                                        .placeholder_text("单位")
                                                        .text(tpl.unit.as_str())
                                                        .on_text_changed(context.callback(
                                                            move |t: Rc<str>| {
                                                                AppMsg::EditCustomTemplateField(
                                                                    ti,
                                                                    2,
                                                                    t.to_string(),
                                                                )
                                                            },
                                                        ))
                                                        .grid_column(0),
                                                    themed_text_box(&pal)
                                                        .placeholder_text("版本")
                                                        .text(tpl.version.as_str())
                                                        .on_text_changed(context.callback(
                                                            move |t: Rc<str>| {
                                                                AppMsg::EditCustomTemplateField(
                                                                    ti,
                                                                    4,
                                                                    t.to_string(),
                                                                )
                                                            },
                                                        ))
                                                        .grid_column(1),
                                                ))
                                                .into(),
                                            themed_text_box(&pal)
                                                .placeholder_text("适用范围")
                                                .text(tpl.scope.as_str())
                                                .on_text_changed(context.callback(
                                                    move |t: Rc<str>| {
                                                        AppMsg::EditCustomTemplateField(
                                                            ti,
                                                            3,
                                                            t.to_string(),
                                                        )
                                                    },
                                                ))
                                                .into(),
                                        ];
                                        for (pi, prm) in tpl.params.iter().enumerate() {
                                            rows.push(
                                                Grid::new()
                                                    .columns([
                                                        GridLength::Pixel(72.0),
                                                        GridLength::Star(1.0),
                                                        GridLength::Pixel(64.0),
                                                        GridLength::Pixel(48.0),
                                                    ])
                                                    .column_spacing(4.0)
                                                    .children((
                                                        TextBlock::new()
                                                            .text(format!(
                                                                "{{{}}}",
                                                                prm.effective_name()
                                                            ))
                                                            .foreground(fg_acc.clone())
                                                            .font_size(11.0)
                                                            .vertical_alignment(
                                                                VerticalAlignment::Center,
                                                            )
                                                            .grid_column(0),
                                                        themed_text_box(&pal)
                                                            .placeholder_text("参数名")
                                                            .text(prm.label.as_str())
                                                            .on_text_changed(context.callback(
                                                                move |t: Rc<str>| {
                                                                    AppMsg::EditCustomTemplateParam(
                                                                        ti,
                                                                        pi,
                                                                        0,
                                                                        t.to_string(),
                                                                    )
                                                                },
                                                            ))
                                                            .grid_column(1),
                                                        themed_text_box(&pal)
                                                            .placeholder_text("默认值")
                                                            .text(prm.default_value.as_str())
                                                            .on_text_changed(context.callback(
                                                                move |t: Rc<str>| {
                                                                    AppMsg::EditCustomTemplateParam(
                                                                        ti,
                                                                        pi,
                                                                        1,
                                                                        t.to_string(),
                                                                    )
                                                                },
                                                            ))
                                                            .grid_column(2),
                                                        themed_text_box(&pal)
                                                            .placeholder_text("单位")
                                                            .text(prm.unit.as_str())
                                                            .on_text_changed(context.callback(
                                                                move |t: Rc<str>| {
                                                                    AppMsg::EditCustomTemplateParam(
                                                                        ti,
                                                                        pi,
                                                                        2,
                                                                        t.to_string(),
                                                                    )
                                                                },
                                                            ))
                                                            .grid_column(3),
                                                    ))
                                                    .into(),
                                            );
                                        }
                                        rows.push(
                                            TextBlock::new()
                                                .text(format!(
                                                    "范围：{}；假设：{}",
                                                    meta.scope,
                                                    meta.assumptions.join("；")
                                                ))
                                                .foreground(fg_mut.clone())
                                                .font_size(10.5)
                                                .text_wrapping(TextWrapping::Wrap)
                                                .into(),
                                        );
                                        items.push(
                                            StackPanel::new().spacing(3.0).children(rows).into(),
                                        );
                                    }
                                    items.push(
                                        Button::new()
                                            .resource_overrides(btn_feedback(&pal))
                                            .horizontal_alignment(HorizontalAlignment::Stretch)
                                            .background(Brush::Solid(pal.btn_bg))
                                            .content(btn_txt_small(
                                                "保存当前公式为自定义模板",
                                                pal.text_acc,
                                            ))
                                            .on_click(
                                                context
                                                    .message(AppMsg::SaveCurrentFormulaAsTemplate),
                                            )
                                            .into(),
                                    );
                                    items
                                }),
                        ),
                        Grid::new().grid_row(2).children((usage_tip,)),
                        Grid::new().grid_row(3).children((result_bar,)),
                        // 确认加入主 CTA：1px #2563EB 描边 + #DBEAFE
                        // 底 + #1E40AF 加粗（深色对应）；未选中目标
                        // 分部时禁用
                        Button::new()
                            .resource_overrides(btn_feedback_cta(&pal))
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .background(Brush::Solid(pal.cta_bg))
                            .padding(Thickness::new(10.0, 8.0, 10.0, 8.0))
                            .is_enabled(wizard_target_ok)
                            .content(btn_txt_bold(
                                "确认并加入计算表",
                                if wizard_target_ok {
                                    pal.cta_text
                                } else {
                                    pal.text_mut
                                },
                            ))
                            .on_click(context.message(AppMsg::ApplyWizardToTree))
                            .grid_row(4),
                    )),
            )
            // beta.34 覆盖式抽屉（同设置弹窗）：右上浮层不占布局列
            .width(if self.client_size_dip.0 > 0.0 {
                (self.client_size_dip.0 - 32.0).clamp(300.0, 380.0)
            } else {
                360.0
            })
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Stretch)
            .margin(Thickness::new(0.0, 52.0, 12.0, 36.0))
            .into()
        } else {
            Grid::new().into()
        };

        // beta.31 C5 状态栏精简：只显示选中分部小计、错误数、
        // 待核对数（未保存由顶部「保存 *」+标题 * 表示；自动算量
        // 说明改结果面板；分隔条预览靠分隔条高亮，目标数值不再
        // 占状态栏）。
        let status_bar = round_card(
            pal.toolbar_bg,
            pal.border,
            Thickness::new(10.0, 5.0, 10.0, 5.0),
            6.0,
            TextBlock::new()
                .text(self.status_bar_text())
                .foreground(fg_mut)
                .font_size(12.0)
                .text_wrapping(TextWrapping::NoWrap)
                .text_trimming(TextTrimming::CharacterEllipsis)
                .max_lines(1),
        )
        .grid_row(3);

        // 1.3.0第2批 行详情右栏占列：计算书展开264/收起36，
        // 余页0；1366x768@125%(~1093DIP)左225+分隔8+右272
        // 后中央约572DIP，工具行/表格横滚仍可用（代码级核宽）
        let (r_split, r_w) = if self.tab == WorkspaceTab::TreeTable {
            (8.0, if self.show_detail_rail { 264.0 } else { 36.0 })
        } else {
            (0.0, 0.0)
        };
        let left_w = self.eff_left_w();
        let mid_cols = [
            GridLength::Pixel(left_w),
            GridLength::Pixel(if self.sidebar_collapsed { 0.0 } else { 8.0 }),
            GridLength::Star(1.0),
            GridLength::Pixel(r_split),
            GridLength::Pixel(r_w),
        ];
        let left_handle = Border::new()
            .background(Brush::Solid(handle_col(1)))
            .width(if matches!(self.drag_preview, Some((1, ..))) {
                5.0
            } else {
                3.0
            })
            .corner_radius(CornerRadius::uniform(2.0))
            .margin(Thickness::new(2.0, 36.0, 2.0, 36.0))
            .grid_column(1);
        let right_handle = if false {
            Border::new()
                .background(Brush::Solid(handle_col(2)))
                .width(if matches!(self.drag_preview, Some((2, ..))) {
                    5.0
                } else {
                    3.0
                })
                .corner_radius(CornerRadius::uniform(2.0))
                .margin(Thickness::new(2.0, 36.0, 2.0, 36.0))
                .grid_column(3)
        } else {
            Border::new().grid_column(3)
        };

        // sub_h 已在 sub_bar 处按固定 Pixel 高算好（见上方说明）
        let root_grid = Grid::new()
            .rows([
                GridLength::Auto,
                GridLength::Pixel(sub_h),
                GridLength::Star(1.0),
                GridLength::Auto,
            ])
            .row_spacing(6.0)
            .margin(Thickness::new(8.0, 6.0, 8.0, 6.0))
            .children((
                top_bar,
                sub_bar,
                Grid::new().columns(mid_cols).grid_row(2).children((
                    sidebar,
                    left_handle,
                    center_workspace,
                    right_handle,
                    detail_rail,
                )),
                status_bar,
            ));

        // beta.30 B1/B2 设置/映射覆盖弹窗：非模态右上浮层，不占
        // sub_bar 行高（工具栏不再被撑开）；切页签自动关闭，✕/再点
        // 开关关闭。列宽 -/+ 已删，拖表头调宽（见 ColDragPressed）。
        let overlay_panel: View = if self.show_settings {
            // 1.3.0第2批 设置居中对话框（遮罩见 settings_mask，
            // Esc/遮罩点击/✕关闭，不推表格）
            let panel_w = if self.client_size_dip.0 > 0.0 {
                (self.client_size_dip.0 - 48.0).clamp(320.0, 520.0)
            } else {
                520.0
            };
            let settings_sender = context.sender();
            let panel_max_h = if self.client_size_dip.1 > 0.0 {
                (self.client_size_dip.1 - 100.0).clamp(240.0, 720.0)
            } else {
                720.0
            };
            // 设置分组小标题（界面与显示/表格与数值/计算口径/诊断与维护）
            let settings_section = |t: &str| {
                TextBlock::new()
                    .text(t.to_string())
                    .foreground(Brush::Solid(pal.text_mut))
                    .font_size(11.5)
                    .font_weight(FontWeight::SEMI_BOLD)
                    .margin(Thickness::new(0.0, 6.0, 0.0, 0.0))
            };
            Border::new()
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Center)
                .on_key_up(RoutedCallback::new(move |info: KeyEventInfo| {
                    if info.key == VirtualKey::ESCAPE {
                        let _ = settings_sender.send(AppMsg::ToggleSettingsPanel);
                        true
                    } else {
                        false
                    }
                }))
                .content(round_card(
                pal.surface_bg,
                pal.border,
                Thickness::new(12.0, 10.0, 12.0, 10.0),
                10.0,
                ScrollViewer::new().max_height(panel_max_h).content(
                    // 右预留 14 给覆盖式滚动条，按钮右缘不被遮挡
                    StackPanel::new()
                        .spacing(8.0)
                        .margin(Thickness::new(0.0, 0.0, 14.0, 0.0))
                        .children((
                        Grid::new()
                            .columns([GridLength::Star(1.0), GridLength::Auto])
                            .column_spacing(8.0)
                            .children((
                                TextBlock::new()
                                    .text("⚙ 设置")
                                    .foreground(fg_acc.clone())
                                    .font_size(14.0)
                                    .vertical_alignment(VerticalAlignment::Center)
                                    .grid_column(0),
                                Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt("✕ 关闭", pal.text_pri))
                                    .on_click(context.message(AppMsg::ToggleSettingsPanel))
                                    .grid_column(1),
                            )),
                        settings_section("界面与显示"),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(6.0)
                            .children((
                                TextBlock::new().text("外观").foreground(fg_mut.clone())
                                    .vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(if !self.settings.is_dark { btn_feedback_sel(&pal) } else { btn_feedback(&pal) })
                                    .background(Brush::Solid(if !self.settings.is_dark { pal.sel_bg } else { pal.btn_bg }))
                                    .content(btn_txt("浅色", if !self.settings.is_dark { pal.sel_text } else { pal.text_pri }))
                                    .on_click(context.message(AppMsg::SetDarkTheme(false))),
                                Button::new().resource_overrides(if self.settings.is_dark { btn_feedback_sel(&pal) } else { btn_feedback(&pal) })
                                    .background(Brush::Solid(if self.settings.is_dark { pal.sel_bg } else { pal.btn_bg }))
                                    .content(btn_txt("深色", if self.settings.is_dark { pal.sel_text } else { pal.text_pri }))
                                    .on_click(context.message(AppMsg::SetDarkTheme(true))),
                                Button::new().resource_overrides(if self.settings.minimize_to_tray {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if self.settings.minimize_to_tray {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        &check_label(
                                            self.settings.minimize_to_tray,
                                            "关闭最小化托盘",
                                        ),
                                        if self.settings.minimize_to_tray {
                                            pal.sel_text
                                        } else {
                                            pal.text_pri
                                        },
                                    ))
                                    .on_click(context.message(AppMsg::ToggleMinimizeToTray)),
                            )),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(6.0)
                            .children((
                                Button::new().resource_overrides(if self.settings.drag_preview_line {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if self.settings.drag_preview_line {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        &check_label(
                                            self.settings.drag_preview_line,
                                            "拖拽预览线",
                                        ),
                                        if self.settings.drag_preview_line {
                                            pal.sel_text
                                        } else {
                                            pal.text_pri
                                        },
                                    ))
                                    .on_click(context.message(AppMsg::ToggleDragPreviewLine)),
                            )),
                        // 说明紧跟开关（不再隔小数位/行高两行）
                        TextBlock::new()
                            .text("拖拽预览线：拖分隔条时只显示预览线，松手应用布局（关=实时跟随）")
                            .foreground(fg_mut.clone())
                            .font_size(11.0)
                            .text_wrapping(TextWrapping::Wrap),
                        settings_section("表格与数值"),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(6.0)
                            .children((
                                TextBlock::new()
                                    .text("小数位")
                                    .foreground(fg_mut.clone())
                                    .vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(if d == 2 {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if d == 2 {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        "2位",
                                        if d == 2 { pal.sel_text } else { pal.text_pri },
                                    ))
                                    .on_click(context.message(AppMsg::SetDecimals(4, 2))),
                                Button::new().resource_overrides(if d == 3 {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if d == 3 {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        "3位",
                                        if d == 3 { pal.sel_text } else { pal.text_pri },
                                    ))
                                    .on_click(context.message(AppMsg::SetDecimals(4, 3))),
                                Button::new().resource_overrides(if d == 4 {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if d == 4 {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        "4位",
                                        if d == 4 { pal.sel_text } else { pal.text_pri },
                                    ))
                                    .on_click(context.message(AppMsg::SetDecimals(4, 4))),
                            )),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(6.0)
                            .children((
                                TextBlock::new()
                                    .text("行高")
                                    .foreground(fg_mut.clone())
                                    .vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(if (row_h - MIN_ROW_H).abs() < 1.5 {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if (row_h - MIN_ROW_H).abs() < 1.5 {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        "紧凑",
                                        if (row_h - MIN_ROW_H).abs() < 1.5 {
                                            pal.sel_text
                                        } else {
                                            pal.text_pri
                                        },
                                    ))
                                    .on_click(context.message(AppMsg::SetRowHeight(MIN_ROW_H))),
                                Button::new().resource_overrides(if (row_h - 36.0).abs() < 1.5 {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if (row_h - 36.0).abs() < 1.5 {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        "标准",
                                        if (row_h - 36.0).abs() < 1.5 {
                                            pal.sel_text
                                        } else {
                                            pal.text_pri
                                        },
                                    ))
                                    .on_click(context.message(AppMsg::SetRowHeight(36.0))),
                                Button::new().resource_overrides(if (row_h - 44.0).abs() < 1.5 {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if (row_h - 44.0).abs() < 1.5 {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        "宽松",
                                        if (row_h - 44.0).abs() < 1.5 {
                                            pal.sel_text
                                        } else {
                                            pal.text_pri
                                        },
                                    ))
                                    .on_click(context.message(AppMsg::SetRowHeight(44.0))),
                                // 微调 -/数值/+ 弱化（小字弱色，与三档预设
                                // 只保留一套主控件，微调为辅）
                                Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .padding(Thickness::new(6.0, 2.0, 6.0, 2.0))
                                    .content(btn_txt_small("−", pal.text_mut))
                                    .on_click(context.message(AppMsg::SetRowHeight(
                                        (row_h - 2.0).clamp(MIN_ROW_H, MAX_ROW_H),
                                    ))),
                                TextBlock::new()
                                    .text(format!("{row_h:.0}"))
                                    .foreground(fg_mut.clone())
                                    .font_size(11.5)
                                    .vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .padding(Thickness::new(6.0, 2.0, 6.0, 2.0))
                                    .content(btn_txt_small("+", pal.text_mut))
                                    .on_click(context.message(AppMsg::SetRowHeight(
                                        (row_h + 2.0).clamp(MIN_ROW_H, MAX_ROW_H),
                                    ))),
                            )),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(6.0)
                            .children((
                                TextBlock::new()
                                    .text("列宽：拖计算书表头竖线调整")
                                    .foreground(fg_mut.clone())
                                    .font_size(11.5)
                                    .vertical_alignment(VerticalAlignment::Center),
                                Button::new().resource_overrides(btn_feedback_danger(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt("重置尺寸", pal.text_pri))
                                    .on_click(context.message(AppMsg::ResetPanelSizes)),
                            )),
                        settings_section("计算口径"),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(6.0)
                            .children((
                                Button::new().resource_overrides(if self.plaster_include_beam_side {
                                        btn_feedback_sel(&pal)
                                    } else {
                                        btn_feedback(&pal)
                                    })
                                    .background(Brush::Solid(if self.plaster_include_beam_side {
                                        pal.sel_bg
                                    } else {
                                        pal.btn_bg
                                    }))
                                    .content(btn_txt(
                                        &check_label(
                                            self.plaster_include_beam_side,
                                            "抹灰含梁侧",
                                        ),
                                        if self.plaster_include_beam_side {
                                            pal.sel_text
                                        } else {
                                            pal.text_pri
                                        },
                                    ))
                                    .on_click(context.message(AppMsg::TogglePlasterBeamSide)),
                                TextBlock::new()
                                    .text(if self.plaster_include_beam_side {
                                        "含梁侧/按毛层高"
                                    } else {
                                        "默认净高（层高-梁高）"
                                    })
                                    .foreground(fg_mut.clone())
                                    .font_size(11.5)
                                    .vertical_alignment(VerticalAlignment::Center),
                            )),
                        TextBlock::new()
                            .text("抹灰含梁侧口径修改后，需重新生成自动算量才生效（已有抹灰行不自动改）")
                            .foreground(Brush::Solid(pal.amber_text))
                            .font_size(11.0)
                            .text_wrapping(TextWrapping::Wrap),
                        settings_section("诊断与维护"),
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(6.0)
                            .children((
                                Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt("导出诊断", pal.text_pri))
                                    .on_click(context.message(AppMsg::ExportDiagnostics)),
                                Button::new().resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt("打开草稿目录", pal.text_pri))
                                    .on_click(context.message(AppMsg::OpenDraftDir)),
                            )),
                    )),
                ),
            )
            .width(panel_w))
            .into()
        } else if self.show_mapping {
            let panel_w = if self.client_size_dip.0 > 0.0 {
                (self.client_size_dip.0 - 32.0).clamp(320.0, 560.0)
            } else {
                560.0
            };
            let mut items: Vec<View> = vec![
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .children((
                        TextBlock::new()
                            .text(format!("映射模板（{} 条）", self.doc.mappings.len()))
                            .foreground(fg_acc.clone())
                            .font_size(14.0)
                            .vertical_alignment(VerticalAlignment::Center),
                        Button::new()
                            .resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(pal.btn_active_bg))
                            .content(btn_txt_small("按映射批量生成", pal.sel_text))
                            .on_click(context.message(AppMsg::ApplyMappings)),
                        Button::new()
                            .resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(pal.btn_bg))
                            .content(btn_txt_small("✕ 关闭", pal.text_pri))
                            .on_click(context.message(AppMsg::ToggleMappingPanel)),
                    ))
                    .into(),
            ];
            if self.doc.mappings.is_empty() {
                items.push(
                    TextBlock::new()
                        .text("暂无映射：在图层列表的图层行点「存映射」保存当前图层")
                        .foreground(fg_mut.clone())
                        .font_size(11.5)
                        .text_wrapping(TextWrapping::Wrap)
                        .into(),
                );
            }
            for (mi, m) in self.doc.mappings.iter().enumerate() {
                let fld = |label: &str, val: &str, field: u8, ph: &str| -> View {
                    Grid::new()
                        .columns([GridLength::Pixel(72.0), GridLength::Star(1.0)])
                        .column_spacing(4.0)
                        .children((
                            TextBlock::new()
                                .text(label)
                                .foreground(fg_mut.clone())
                                .font_size(11.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .grid_column(0),
                            themed_text_box(&pal)
                                .placeholder_text(ph)
                                .text(val)
                                .on_text_changed(context.callback(move |t: Rc<str>| {
                                    AppMsg::EditMappingField(mi, field, t.to_string())
                                }))
                                .grid_column(1),
                        ))
                        .into()
                };
                items.push(
                    StackPanel::new()
                        .spacing(3.0)
                        .children((
                            StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(5.0)
                                .children((
                                    TextBlock::new()
                                        .text(format!(
                                            "[{}] {} → {}",
                                            m.layer_pattern,
                                            if m.block_pattern.is_empty() {
                                                m.category.clone()
                                            } else {
                                                format!("图块{}", m.block_pattern)
                                            },
                                            m.item_name
                                        ))
                                        .foreground(fg_pri.clone())
                                        .font_size(11.5)
                                        .text_wrapping(TextWrapping::Wrap)
                                        .vertical_alignment(VerticalAlignment::Center),
                                    Button::new()
                                        .resource_overrides(btn_feedback_danger(&pal))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .content(btn_txt_small("删除", pal.text_pri))
                                        .on_click(context.message(AppMsg::DeleteMapping(mi))),
                                )),
                            fld("目标清单项", &m.item_name, 0, "如 砌体墙工程量"),
                            fld(
                                "公式模板",
                                &m.formula_template,
                                1,
                                "{LEN}*2.8[墙高]*0.24[墙厚]",
                            ),
                            fld("单位", &m.unit, 2, "m³/m²/樘"),
                            fld("图层模式", &m.layer_pattern, 3, "支持 * 通配"),
                            fld("图块模式", &m.block_pattern, 4, "空=不限图块"),
                            fld("构件类别", &m.category, 5, "墙/柱/梁/门窗"),
                        ))
                        .into(),
                );
            }
            round_card(
                pal.grp1_bg,
                pal.sel_bar,
                Thickness::new(12.0, 10.0, 12.0, 10.0),
                10.0,
                ScrollViewer::new()
                    .max_height(560.0)
                    .content(StackPanel::new().spacing(6.0).children(items)),
            )
            .width(panel_w)
            .horizontal_alignment(HorizontalAlignment::Right)
            .vertical_alignment(VerticalAlignment::Top)
            .margin(Thickness::new(0.0, 52.0, 12.0, 0.0))
            .into()
        } else {
            Grid::new().into()
        };

        // beta.31 C5 自动算量结果面板：非模态浮层（同设置/映射
        // 覆盖层口径），长说明可滚动、✕ 关闭；生成后切到计算书
        // 时面板仍在，用户看完说明再关，不被状态栏截断。
        let auto_result_panel: View = match &self.auto_result {
            Some(text) => {
                let panel_w = if self.client_size_dip.0 > 0.0 {
                    (self.client_size_dip.0 - 32.0).clamp(320.0, 640.0)
                } else {
                    640.0
                };
                round_card(
                    pal.grp1_bg,
                    pal.sel_bar,
                    Thickness::new(12.0, 10.0, 12.0, 10.0),
                    10.0,
                    StackPanel::new().spacing(8.0).children((
                        StackPanel::new()
                            .orientation(Orientation::Horizontal)
                            .spacing(8.0)
                            .children((
                                TextBlock::new()
                                    .text("自动算量结果")
                                    .foreground(fg_acc.clone())
                                    .font_size(14.0)
                                    .vertical_alignment(VerticalAlignment::Center),
                                Button::new()
                                    .resource_overrides(btn_feedback(&pal))
                                    .background(Brush::Solid(pal.btn_bg))
                                    .content(btn_txt("✕ 关闭", pal.text_pri))
                                    .on_click(context.message(AppMsg::CloseAutoResult)),
                            )),
                        ScrollViewer::new().max_height(150.0).content(
                            TextBlock::new()
                                .text(text.as_str())
                                .foreground(fg_pri.clone())
                                .font_size(12.5)
                                .text_wrapping(TextWrapping::Wrap),
                        ),
                    )),
                )
                // beta.33 结果改底部条，不再遮挡画布中央/右上图纸
                .width(panel_w)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Bottom)
                .margin(Thickness::new(12.0, 0.0, 12.0, 36.0))
                .into()
            }
            None => Grid::new().into(),
        };

        // beta.33 A4 门窗高度分组（类型+规格宽，无编号高者）
        let dw_height_rows: Vec<View> = {
            let mut groups: BTreeMap<String, usize> = BTreeMap::new();
            for (i, c) in self.geo_candidates.iter().enumerate() {
                if !self.geo_checked.get(i).copied().unwrap_or(false) {
                    continue;
                }
                if c.kind != GeoKind::Door && c.kind != GeoKind::Window {
                    continue;
                }
                if c.spec_height_mm.filter(|v| *v > 0.0).is_some() {
                    continue;
                }
                let w = c
                    .spec_width_mm
                    .map(|v| v / 1000.0)
                    .filter(|v| *v > 0.0)
                    .unwrap_or(c.length_m);
                let key = format!(
                    "{}{}",
                    if c.kind == GeoKind::Door {
                        "门"
                    } else {
                        "窗"
                    },
                    spec_width_mm(w)
                );
                *groups.entry(key).or_insert(0) += 1;
            }
            groups
                .into_iter()
                .take(12)
                .map(|(key, n)| {
                    let cur = self.dw_height_inputs.get(&key).cloned().unwrap_or_else(|| {
                        self.dw_height_overrides
                            .get(&key)
                            .map(|v| v.to_string())
                            .unwrap_or_default()
                    });
                    let k2 = key.clone();
                    Grid::new()
                        .columns([
                            GridLength::Pixel(150.0),
                            GridLength::Pixel(110.0),
                            GridLength::Star(1.0),
                        ])
                        .column_spacing(6.0)
                        .children((
                            TextBlock::new()
                                .text(format!("{key}宽 ×{n}樘 高(m)"))
                                .foreground(fg_pri.clone())
                                .font_size(12.0)
                                .vertical_alignment(VerticalAlignment::Center)
                                .grid_column(0),
                            themed_text_box(&pal)
                                .placeholder_text(if key.starts_with('门') {
                                    "如2.1"
                                } else {
                                    "如1.5"
                                })
                                .text(cur.as_str())
                                .on_text_changed(context.callback(move |s: Rc<str>| {
                                    AppMsg::EditDwHeight(k2.clone(), s.to_string())
                                }))
                                .grid_column(1),
                            TextBlock::new()
                                .text(if self.dw_height_overrides.contains_key(&key) {
                                    "✓已填"
                                } else {
                                    "未填→占位待补"
                                })
                                .foreground(fg_mut.clone())
                                .font_size(11.5)
                                .vertical_alignment(VerticalAlignment::Center)
                                .grid_column(2),
                        ))
                        .into()
                })
                .collect()
        };
        // beta.35 A8 构造柱按编号填截面/柱高
        let tie_rows: Vec<View> = self
            .tie_column_groups_preview()
            .into_iter()
            .take(8)
            .map(|(code, n)| {
                let field_box = |field: &str, hint: &str| {
                    let key = format!("{code}|{field}");
                    let cur = self.tie_inputs.get(&key).cloned().unwrap_or_else(|| {
                        self.tie_overrides
                            .get(&key)
                            .map(|v| v.to_string())
                            .unwrap_or_default()
                    });
                    let k2 = key.clone();
                    themed_text_box(&pal)
                        .placeholder_text(hint.to_string())
                        .text(cur.as_str())
                        .on_text_changed(context.callback(move |s: Rc<str>| {
                            AppMsg::EditTieField(k2.clone(), s.to_string())
                        }))
                };
                let filled = ["w", "d", "h"]
                    .iter()
                    .all(|f| self.tie_overrides.contains_key(&format!("{code}|{f}")));
                Grid::new()
                    .columns([
                        GridLength::Pixel(110.0),
                        GridLength::Pixel(62.0),
                        GridLength::Pixel(62.0),
                        GridLength::Pixel(72.0),
                        GridLength::Pixel(62.0),
                        GridLength::Star(1.0),
                    ])
                    .column_spacing(5.0)
                    .children((
                        TextBlock::new()
                            .text(format!("构造柱{code}×{n}根"))
                            .foreground(fg_pri.clone())
                            .font_size(12.0)
                            .vertical_alignment(VerticalAlignment::Center)
                            .grid_column(0),
                        field_box("w", "宽mm").grid_column(1),
                        field_box("d", "深mm").grid_column(2),
                        field_box("tooth", "马牙槎mm").grid_column(3),
                        field_box("h", "柱高m").grid_column(4),
                        TextBlock::new()
                            .text(if filled {
                                "✓已填"
                            } else {
                                "未填→占位待补"
                            })
                            .foreground(fg_mut.clone())
                            .font_size(11.5)
                            .vertical_alignment(VerticalAlignment::Center)
                            .grid_column(5),
                    ))
                    .into()
            })
            .collect();
        // beta.33 生成前预览确认面板（底部居中，确认才写入）
        let auto_preview_panel: View = match &self.auto_preview {
            Some((text, all)) => {
                let all = *all;
                round_card(
                    pal.grp1_bg,
                    pal.sel_bar,
                    Thickness::new(20.0, 16.0, 20.0, 16.0),
                    10.0,
                    StackPanel::new().spacing(10.0).children((
                        TextBlock::new()
                            .text("生成前预览（确认后写入计算书）")
                            .foreground(fg_acc.clone())
                            .font_size(14.0),
                        ScrollViewer::new().max_height(180.0).content(
                            TextBlock::new()
                                .text(text.as_str())
                                .foreground(fg_pri.clone())
                                .font_size(12.5)
                                .text_wrapping(TextWrapping::Wrap),
                        ),
                        StackPanel::new().spacing(4.0).children(dw_height_rows),
                        StackPanel::new().spacing(4.0).children(tie_rows),
                        Grid::new()
                            .height(40.0)
                            .min_height(40.0)
                            .max_height(40.0)
                            .children((StackPanel::new()
                                .orientation(Orientation::Horizontal)
                                .spacing(8.0)
                                .horizontal_alignment(HorizontalAlignment::Right)
                                .children((
                                    Button::new()
                                        .resource_overrides(btn_feedback(&pal))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .padding(Thickness::new(16.0, 7.0, 16.0, 7.0))
                                        .content(btn_txt("取消", pal.text_pri))
                                        .on_click(context.message(AppMsg::CancelAutoPreview)),
                                    Button::new()
                                        .resource_overrides(btn_feedback(&pal))
                                        .background(Brush::Solid(pal.btn_bg))
                                        .padding(Thickness::new(16.0, 7.0, 16.0, 7.0))
                                        .content(btn_txt("确认生成", pal.text_pri))
                                        .on_click(context.message(AppMsg::ConfirmAutoPreview(all))),
                                )),)),
                    )),
                )
                .width(560.0)
                .horizontal_alignment(HorizontalAlignment::Center)
                .vertical_alignment(VerticalAlignment::Bottom)
                .margin(Thickness::new(12.0, 0.0, 12.0, 36.0))
                .into()
            }
            None => Grid::new().into(),
        };

        let fx_overlay: View = if self.fx_expanded && !self.draft.formula.trim().is_empty() {
            let parts = split_formula_top_level(&self.draft.formula);
            let mut items: Vec<View> = vec![
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((
                        TextBlock::new()
                            .text("fx 全文（Esc 收起）")
                            .foreground(fg_acc.clone())
                            .font_size(13.0),
                        Button::new()
                            .resource_overrides(btn_feedback(&pal))
                            .background(Brush::Solid(pal.btn_bg))
                            .content(btn_txt_small("✕ 收起", pal.text_pri))
                            .on_click(context.message(AppMsg::ToggleFxExpand)),
                    ))
                    .into(),
                themed_text_box(&pal)
                    .text(self.draft.formula.as_str())
                    .text_wrapping(TextWrapping::Wrap)
                    .accepts_return(false)
                    .height(110.0)
                    .min_height(110.0)
                    .max_height(110.0)
                    .on_text_changed(context.callback(msg_edit_formula))
                    .into(),
            ];
            if parts.len() > 1 {
                items.push(
                    TextBlock::new()
                        .text("顶层 +/- 逐项拆解：")
                        .foreground(fg_mut.clone())
                        .font_size(11.5)
                        .into(),
                );
                for (i, part) in parts.iter().enumerate() {
                    items.push(
                        TextBlock::new()
                            .text(format!("{}. {part}", i + 1))
                            .foreground(fg_pri.clone())
                            .font_size(11.5)
                            .text_wrapping(TextWrapping::Wrap)
                            .into(),
                    );
                }
            }
            round_card(
                pal.grp1_bg,
                pal.sel_bar,
                Thickness::new(14.0, 10.0, 14.0, 10.0),
                10.0,
                ScrollViewer::new()
                    .max_height(420.0)
                    .content(StackPanel::new().spacing(5.0).children(items)),
            )
            .width(if self.client_size_dip.0 > 0.0 {
                (self.client_size_dip.0 - 48.0).clamp(320.0, 900.0)
            } else {
                900.0
            })
            .horizontal_alignment(HorizontalAlignment::Center)
            .vertical_alignment(VerticalAlignment::Top)
            .margin(Thickness::new(12.0, 120.0, 12.0, 0.0))
            .into()
        } else {
            Grid::new().into()
        };
        // 1.3.0 菜单浮层：新建/打开/⋯更多展开为浮层，不推表格。
        let menu_overlay: View = if self.show_new_menu
            || self.show_open_menu
            || self.show_more_buttons
            || self.show_tree_menu
        {
            let item = |label: &str, msg: AppMsg, context: &mut ViewContext<Self>| -> View {
                Button::new()
                    .resource_overrides(btn_feedback(&pal))
                    .background(Brush::Solid(Color::transparent()))
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .content(btn_txt(label, pal.text_pri))
                    .on_click(context.message(msg))
                    .into()
            };
            let (items, left, width): (Vec<View>, f64, f64) = if self.show_new_menu {
                (
                    vec![
                        item("新建空白", AppMsg::NewBlankProject, context),
                        item("按分部新建…", AppMsg::ToggleNewProjBar, context),
                        item("打开工程 (.gcsp)", AppMsg::PickOpenProject, context),
                        item("打开示例", AppMsg::OpenSampleProject, context),
                    ],
                    560.0,
                    210.0,
                )
            } else if self.show_open_menu {
                (
                    vec![
                        item("打开工程 (.gcsp)", AppMsg::PickOpenProject, context),
                        item("打开示例", AppMsg::OpenSampleProject, context),
                    ],
                    640.0,
                    210.0,
                )
            } else if self.show_tree_menu {
                // 1.3.0第2批 左树⋯菜单：选中节点全部操作浮层
                let head = if let Some(fid) = &self.selected_folder_id {
                    format!("文件夹：{}", self.doc.folder_name(fid))
                } else {
                    format!("计算表：{}", self.doc.sheet_name(&self.doc.active_sheet_id))
                };
                let mut v: Vec<View> = vec![
                    TextBlock::new()
                        .text(head)
                        .foreground(fg_mut.clone())
                        .font_size(11.5)
                        .into(),
                    item("＋ 新建文件夹", AppMsg::AddCalcFolder, context),
                    item("＋ 新建计算表", AppMsg::AddCalcSheet, context),
                    item("重命名（原地编辑）", AppMsg::BeginTreeRename, context),
                ];
                if self.selected_folder_id.is_none() {
                    v.push(item("复制计算表", AppMsg::DuplicateCalcSheet, context));
                }
                v.push(item(
                    "移入…（循环选择位置）",
                    AppMsg::MoveTreeNodeInto,
                    context,
                ));
                v.push(item("上移", AppMsg::TreeMoveSibling(-1), context));
                v.push(item("下移", AppMsg::TreeMoveSibling(1), context));
                if self.selected_folder_id.is_some() {
                    v.push(item("删除文件夹", AppMsg::DeleteCalcFolder, context));
                } else {
                    v.push(item("删除计算表", AppMsg::DeleteCalcSheet, context));
                    v.push(item(
                        "导出当前表 Excel",
                        AppMsg::PickExportXlsx(true),
                        context,
                    ));
                    v.push(item("导出当前表 PDF", AppMsg::PickExportPdf(true), context));
                }
                (v, 16.0, 220.0)
            } else {
                let check_label = if !self.check_ran {
                    "公式检查".to_string()
                } else if self.check_issues.iter().any(|i| i.is_error()) {
                    "公式检查 ✕ 有错误".to_string()
                } else if !self.check_issues.is_empty() {
                    "公式检查 ⚠ 有警告".to_string()
                } else {
                    "公式检查 ✓".to_string()
                };
                (
                    vec![
                        item(&check_label, AppMsg::RunFormulaCheck, context),
                        item(
                            "本分部全部标为已核对",
                            AppMsg::VerifyCurrentDivision,
                            context,
                        ),
                        item(
                            &format!("工程参数({})", self.doc.parameters.len()),
                            AppMsg::ToggleParamsPanel,
                            context,
                        ),
                        item("升一级", AppMsg::PromoteLevel, context),
                        item("降一级", AppMsg::DemoteLevel, context),
                        item("上移", AppMsg::MoveRowUp, context),
                        item("下移", AppMsg::MoveRowDown, context),
                        item("全部展开", AppMsg::ExpandAllGroups(true), context),
                        item("全部收起", AppMsg::ExpandAllGroups(false), context),
                        item(
                            if self.focus_only {
                                "查看全景"
                            } else {
                                "只看本分部"
                            },
                            AppMsg::ToggleFocusOnly,
                            context,
                        ),
                        item("插入 [注释]", AppMsg::AppendFormulaToken("[注释]"), context),
                        item("插入 ()", AppMsg::AppendFormulaToken("()"), context),
                        item("保存为模板", AppMsg::SaveCurrentFormulaAsTemplate, context),
                        item(
                            if self.settings.show_location_col {
                                "部位列 ✓"
                            } else {
                                "部位列"
                            },
                            AppMsg::ToggleTableColumn(3),
                            context,
                        ),
                        item(
                            if self.settings.show_ref_col {
                                "引用列 ✓"
                            } else {
                                "引用列"
                            },
                            AppMsg::ToggleTableColumn(0),
                            context,
                        ),
                        item(
                            if self.settings.show_source_col {
                                "来源列 ✓"
                            } else {
                                "来源列"
                            },
                            AppMsg::ToggleTableColumn(1),
                            context,
                        ),
                        item(
                            if self.settings.show_note_col {
                                "备注列 ✓"
                            } else {
                                "备注列"
                            },
                            AppMsg::ToggleTableColumn(2),
                            context,
                        ),
                    ],
                    470.0,
                    230.0,
                )
            };
            round_card(
                pal.surface_bg,
                pal.border,
                Thickness::new(8.0, 8.0, 8.0, 8.0),
                8.0,
                ScrollViewer::new()
                    .max_height(520.0)
                    .content(StackPanel::new().spacing(2.0).children(items)),
            )
            .width(width)
            .horizontal_alignment(HorizontalAlignment::Left)
            .vertical_alignment(VerticalAlignment::Top)
            .margin(Thickness::new(
                left,
                if self.show_tree_menu { 150.0 } else { 58.0 },
                12.0,
                0.0,
            ))
            .into()
        } else {
            Grid::new().into()
        };
        // v1.2.2 外层 Grid 显式 Star 列/行锁定客户区：无列定义时
        // 列宽按子项期望宽（顶栏/表格期望宽可超客户区），右对齐
        // 浮层（设置/模板抽屉）会锚到超宽列的右缘、右部伸出窗口
        // 被遮挡（Hardy v1.2.1 实测）。Star 后浮层右缘=客户区右缘。
        let outer = Grid::new()
            .columns([GridLength::Star(1.0)])
            .rows([GridLength::Star(1.0)])
            .children((
                Border::new().background(Brush::Solid(pal.canvas_bg)),
                root_grid,
                wizard_panel,
                // 1.3.0第2批 设置遮罩：点击关闭（对话框在上层）
                if self.show_settings {
                    <Button as Into<View>>::into(
                        Button::new()
                            .resource_overrides(btn_feedback_mask(Color::argb(110, 0, 0, 0)))
                            .background(Brush::Solid(Color::argb(110, 0, 0, 0)))
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .vertical_alignment(VerticalAlignment::Stretch)
                            .content(TextBlock::new().text(""))
                            .on_click(context.message(AppMsg::ToggleSettingsPanel)),
                    )
                } else {
                    Grid::new().into()
                },
                overlay_panel,
                auto_result_panel,
                auto_preview_panel,
                fx_overlay,
                // 1.3.1 菜单遮罩：透明铺满，点任意处收起菜单
                if self.any_menu_open() {
                    <Button as Into<View>>::into(
                        Button::new()
                            .resource_overrides(btn_feedback_mask(Color::transparent()))
                            .background(Brush::Solid(Color::transparent()))
                            .horizontal_alignment(HorizontalAlignment::Stretch)
                            .vertical_alignment(VerticalAlignment::Stretch)
                            .content(TextBlock::new().text(""))
                            .on_click(context.message(AppMsg::CloseMenus)),
                    )
                } else {
                    Grid::new().into()
                },
                menu_overlay,
            ));
        let esc_sender = context.sender();
        let outer = Border::new()
            .on_key_up(RoutedCallback::new(move |info: KeyEventInfo| {
                if info.key == VirtualKey::ESCAPE {
                    let _ = esc_sender.send(AppMsg::EscapePressed);
                    true
                } else {
                    false
                }
            }))
            .content(outer);
        let dirty_mark = if self.is_dirty { " *" } else { "" };
        let title = format!(
            "松鼠算量 v{}{dirty_mark} - 工程量计算书",
            env!("CARGO_PKG_VERSION")
        );
        context.window_frame(&title, outer)
    }
}

/// beta.13 日志文件：%TEMP%/squirrel_qty/app.log（追加，超 1MB 截断重写）
fn log_path() -> PathBuf {
    std::env::temp_dir().join("squirrel_qty").join("app.log")
}

fn log_line(msg: &str) {
    let path = log_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 1_000_000 {
        let _ = std::fs::remove_file(&path);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

fn read_log_tail(max_lines: usize) -> String {
    match std::fs::read_to_string(log_path()) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().collect();
            let start = lines.len().saturating_sub(max_lines);
            lines[start..].join("\n")
        }
        Err(_) => "（无日志文件）".into(),
    }
}

fn main() {
    // beta.13 崩溃日志：panic 时写 app.log + crash.log，再走默认处理
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("PANIC: {info}");
        log_line(&msg);
        let crash = std::env::temp_dir().join("squirrel_qty").join("crash.log");
        if let Some(dir) = crash.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(
            &crash,
            format!(
                "松鼠算量 {} 崩溃\n{msg}\n请把汇总页「导出诊断包」文件发给开发者排障",
                env!("CARGO_PKG_VERSION")
            ),
        );
        default_hook(info);
    }));
    log_line(&format!("启动 songshu-qto {}", env!("CARGO_PKG_VERSION")));
    App::run_component::<GcspApp>(()).unwrap();
}
