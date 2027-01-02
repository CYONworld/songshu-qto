//! 图层/图块指认（评审步骤4）：几何识别前由用户指认每个图层/
//! 图块是什么构件，识别只保留指认对应的候选——解决「未知图层
//! 家具平行线与真墙几何不可区分」一类误判（见 `geometry` 模块
//! 已知局限）。流程：`preselect_assignments` 按名称预选
//! （confirmed=false）→ 界面让用户核对/改选并确认 →
//! `detect_geometry_candidates_assigned` 按确认结果过滤。
//!
//! 过滤口径：
//! - assignments 为空或无一 confirmed：等同
//!   `detect_geometry_candidates`（未指认不改变原行为）；
//! - 有 confirmed 时只保留指认对应的候选：墙候选只来自指认为
//!   Wall/ConcreteWall 的图层/图块（混凝土墙候选 kind 仍为
//!   GeoKind::Wall，靠 `GeoCandidate.is_concrete_wall` 区分，
//!   确认指认会回写该标志覆盖名称预判），柱只 Column，
//!   门/窗只 DoorWindow；
//!   Furniture/Ignore/Beam/Other 指认与未指认（无 confirmed
//!   条目）的图层/图块一律排除；
//! - 候选带来源图块实例且该图块有 confirmed 指认时，以图块
//!   指认为准（比图层更具体）；否则以候选图层指认为准。

use crate::geometry::{
    GeoCandidate, GeoKind, WallMaterialClass, block_name_kind, detect_geometry_candidates,
    is_nonstructural_layer,
};
pub use crate::geometry::{is_structural_reference_layer, is_suspicious_wall_layer};
use crate::{CadDocument, ComponentCategory, classify_layer_category};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

/// 图层/图块指认类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AssignKind {
    Wall,
    /// 混凝土墙（剪力墙/核心筒，beta.29）：与普通墙分开计量
    ConcreteWall,
    Column,
    DoorWindow,
    Beam,
    Furniture,
    Ignore,
    Other,
}

impl AssignKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Wall => "墙体",
            Self::ConcreteWall => "混凝土墙",
            Self::Column => "柱子",
            Self::DoorWindow => "门窗",
            Self::Beam => "梁",
            Self::Furniture => "家具",
            Self::Ignore => "忽略",
            Self::Other => "其他",
        }
    }
    pub fn from_label(label: &str) -> Self {
        match label.trim() {
            // beta.32：砖砌体墙别名与 classify_layer_category 同步
            "墙体" | "墙" | "砖墙" | "砖砌体" | "砌体墙" | "砌体" | "填充墙" | "隔墙" | "内墙"
            | "外墙" => Self::Wall,
            "混凝土墙" | "剪力墙" => Self::ConcreteWall,
            "柱子" | "柱" => Self::Column,
            "门窗" | "门" | "窗" => Self::DoorWindow,
            "梁" => Self::Beam,
            "家具" => Self::Furniture,
            "忽略" => Self::Ignore,
            _ => Self::Other,
        }
    }
    pub fn all() -> [Self; 8] {
        [
            Self::Wall,
            Self::ConcreteWall,
            Self::Column,
            Self::DoorWindow,
            Self::Beam,
            Self::Furniture,
            Self::Ignore,
            Self::Other,
        ]
    }
}

/// 一条图层/图块指认。`is_block=false` 为图层名，`true` 为图块名；
/// `confirmed` 为用户已确认（预选时为 false）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerAssignment {
    pub name: String,
    pub is_block: bool,
    pub kind: AssignKind,
    pub confirmed: bool,
}

/// 按名称预选指认类别：图层名分类（墙/柱/梁/门窗）优先，
/// 轴线/标注→Ignore，家具/楼梯等非结构→Furniture，其余 Other；
/// 图块名另按命名惯例（M0921→门窗、KZ1→柱，见 geometry）。
/// beta.32：砖/砌体/填充墙/隔墙/内墙/外墙经
/// `classify_layer_category` 预选 Wall（纯填充仍 Ignore），
/// 混凝土墙仍预选 ConcreteWall，与分类口径同步。
fn preselect_kind(name: &str, is_block: bool) -> AssignKind {
    if is_block {
        match block_name_kind(name) {
            Some(GeoKind::Door | GeoKind::Window) => return AssignKind::DoorWindow,
            Some(GeoKind::Column) => return AssignKind::Column,
            _ => {}
        }
    }
    match classify_layer_category(name) {
        ComponentCategory::Wall => AssignKind::Wall,
        ComponentCategory::ConcreteWall => AssignKind::ConcreteWall,
        ComponentCategory::Column => AssignKind::Column,
        ComponentCategory::DoorWindow => AssignKind::DoorWindow,
        ComponentCategory::Beam => AssignKind::Beam,
        ComponentCategory::Axis | ComponentCategory::Annotation => AssignKind::Ignore,
        ComponentCategory::Other => {
            if is_nonstructural_layer(name) {
                AssignKind::Furniture
            } else {
                AssignKind::Other
            }
        }
    }
}

/// 图层 + 图块名清单按名称预选（confirmed=false 待用户确认）。
/// 图层取 doc.layers 与图元/图块实例/文字中出现的图层并集；
/// 图块取图块实例与各图层 block_counts 的块名并集。
/// 顺序确定：图层在前（名称序），图块在后（名称序）。
pub fn preselect_assignments(doc: &CadDocument) -> Vec<LayerAssignment> {
    let mut layers: BTreeSet<String> = doc.layers.keys().cloned().collect();
    for prim in &doc.primitives {
        layers.insert(prim.layer().to_string());
    }
    for block in &doc.block_instances {
        layers.insert(block.layer.clone());
    }
    for text in &doc.text_items {
        layers.insert(text.layer.clone());
    }

    let mut blocks: BTreeSet<String> = doc.block_instances.iter().map(|b| b.name.clone()).collect();
    for stat in doc.layers.values() {
        blocks.extend(stat.block_counts.keys().cloned());
    }

    let mut out: Vec<LayerAssignment> = layers
        .into_iter()
        .map(|name| LayerAssignment {
            kind: preselect_kind(&name, false),
            name,
            is_block: false,
            confirmed: false,
        })
        .collect();
    out.extend(blocks.into_iter().map(|name| LayerAssignment {
        kind: preselect_kind(&name, true),
        name,
        is_block: true,
        confirmed: false,
    }));
    out
}

/// 按图层/图块指认过滤的几何识别（口径见模块文档）。
pub fn detect_geometry_candidates_assigned(
    doc: &CadDocument,
    assignments: &[LayerAssignment],
) -> Vec<GeoCandidate> {
    let confirmed: HashMap<(bool, &str), AssignKind> = assignments
        .iter()
        .filter(|a| a.confirmed)
        .map(|a| ((a.is_block, a.name.as_str()), a.kind))
        .collect();
    let cands = detect_geometry_candidates(doc);
    if confirmed.is_empty() {
        return cands;
    }
    cands
        .into_iter()
        .filter_map(|mut c| {
            // 图块指认优先（候选来自图块展开/图块名且块名已指认）
            let assigned = c
                .block_instance
                .and_then(|i| doc.block_instances.get(i))
                .and_then(|b| confirmed.get(&(true, b.name.as_str())).copied())
                .or_else(|| confirmed.get(&(false, c.layer.as_str())).copied());
            match (c.kind, assigned) {
                (GeoKind::Wall, Some(kind @ (AssignKind::Wall | AssignKind::ConcreteWall))) => {
                    // 用户确认指认为准：回写混凝土墙标志与材质
                    // 判定（改指认普通墙层为混凝土墙、或反之，
                    // 都以确认为准），清除默认排除并恢复置信度
                    // 到默认勾选线以上（排除封顶不再适用）。
                    // 指认混凝土墙时保留剪力墙判定（证据更细）。
                    c.material_class = match kind {
                        AssignKind::Wall => WallMaterialClass::Masonry,
                        _ if c.material_class == WallMaterialClass::ShearWall => {
                            WallMaterialClass::ShearWall
                        }
                        _ => WallMaterialClass::ConcreteWall,
                    };
                    c.is_concrete_wall = c.material_class.is_concrete();
                    c.material_basis = format!(
                        "图层[{}]已确认指认为{}·厚{:.0}mm→{}（原判定：{}）",
                        c.layer,
                        kind.label(),
                        c.width_m * 1000.0,
                        c.material_class.label(),
                        c.material_basis
                    );
                    if c.exclusion_reason.take().is_some() {
                        c.confidence = c.confidence.max(0.65);
                    }
                    Some(c)
                }
                (GeoKind::Column, Some(AssignKind::Column))
                | (GeoKind::Door | GeoKind::Window, Some(AssignKind::DoorWindow)) => Some(c),
                _ => None,
            }
        })
        .collect()
}

/// beta.34 A6 默认勾选修正报告（界面明示待核对用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SuspiciousWallReport {
    /// 因可疑/非墙图层被默认取消勾选的墙候选数
    pub unchecked_suspicious: usize,
    /// 因 S- 结构参照被默认取消勾选（待指认）的墙候选数
    pub unchecked_structural: usize,
    /// 本批是否存在明确墙层墙候选
    pub has_explicit_wall_layer: bool,
}

/// beta.34 A6：在阈值默认勾选结果上修正墙候选——
/// - S- 结构参照墙：默认不勾（待指认），除非该图层已被用户
///   确认指认为墙体/混凝土墙（confirmed_wall_layers 含该层名）；
/// - 已存在明确墙层（非 S- 的墙类图层墙候选，或确认指认墙层）
///   时，其他图层（非墙类，含 EVTR/看线等可疑层）的墙候选
///   默认不勾；无明确墙层时不一刀切（无墙层图纸仍靠几何候选）。
/// 只改墙候选的 checked，其余类别不动；返回报告供明示。
pub fn apply_suspicious_wall_defaults(
    cands: &[GeoCandidate],
    checked: &mut [bool],
    confirmed_wall_layers: &std::collections::HashSet<String>,
) -> SuspiciousWallReport {
    let has_explicit = cands.iter().any(|c| {
        c.kind == GeoKind::Wall
            && !is_structural_reference_layer(&c.layer)
            && (classify_layer_category(&c.layer).is_wall()
                || confirmed_wall_layers.contains(&c.layer))
    });
    let mut report = SuspiciousWallReport {
        has_explicit_wall_layer: has_explicit,
        ..Default::default()
    };
    for (c, ck) in cands.iter().zip(checked.iter_mut()) {
        if c.kind != GeoKind::Wall || !*ck {
            continue;
        }
        if confirmed_wall_layers.contains(&c.layer) {
            continue;
        }
        if is_structural_reference_layer(&c.layer) {
            *ck = false;
            report.unchecked_structural += 1;
        } else if c.exclusion_reason.is_some() {
            // beta.5：带排除原因（楼梯/看线/孤立簇等）默认不勾，
            // 不依赖是否存在明确墙层
            *ck = false;
            report.unchecked_suspicious += 1;
        } else if has_explicit && !classify_layer_category(&c.layer).is_wall() {
            *ck = false;
            report.unchecked_suspicious += 1;
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BlockInstance, CadPrimitive, ImportDiagnostics, LayerStat};
    use std::collections::BTreeMap;

    fn line(layer: &str, x1: f64, y1: f64, x2: f64, y2: f64) -> CadPrimitive {
        CadPrimitive::Line {
            layer: layer.into(),
            x1,
            y1,
            x2,
            y2,
            color_idx: 7,
            block_instance: None,
        }
    }

    /// 墙图层真墙 + 家具图层平行线（几何同真墙）+ 柱图层矩形柱
    /// + M0921 门图块 + 标注图层。
    fn make_doc() -> CadDocument {
        let prims = vec![
            line("A-WALL", 0.0, 0.0, 3600.0, 0.0),
            line("A-WALL", 0.0, 240.0, 3600.0, 240.0),
            line("家具", 0.0, 2000.0, 1800.0, 2000.0),
            line("家具", 0.0, 2240.0, 1800.0, 2240.0),
            CadPrimitive::Polyline {
                layer: "S-COLUMN".into(),
                pts: vec![
                    (5000.0, 0.0),
                    (5400.0, 0.0),
                    (5400.0, 400.0),
                    (5000.0, 400.0),
                ],
                closed: true,
                color_idx: 7,
                block_instance: None,
            },
        ];
        let mut layers = BTreeMap::new();
        for name in ["A-WALL", "家具", "S-COLUMN", "标注"] {
            layers.insert(
                name.to_string(),
                LayerStat {
                    layer_name: name.to_string(),
                    visible: true,
                    ..Default::default()
                },
            );
        }
        CadDocument {
            display_name: "synthetic".into(),
            source_sha256: "test".into(),
            primitives: prims,
            layers,
            bounds: (0.0, 0.0, 10000.0, 10000.0),
            view_bounds: None,
            raw_entity_count: 0,
            diagnostics: ImportDiagnostics::default(),
            note: String::new(),
            scale: 0.001,
            unit_source: Default::default(),
            unit_label: "mm".into(),
            insunits_code: None,
            block_instances: vec![BlockInstance {
                layer: "门窗".into(),
                name: "M0921".into(),
                x: 8000.0,
                y: 0.0,
                parent_instance: None,
                depth: 1,
            }],
            text_items: Vec::new(),
            underlay: None,
        }
    }

    #[test]
    fn preselect_by_name() {
        let doc = make_doc();
        let pre = preselect_assignments(&doc);
        let get = |name: &str, is_block: bool| {
            pre.iter()
                .find(|a| a.name == name && a.is_block == is_block)
                .unwrap_or_else(|| panic!("缺 {name} is_block={is_block}: {pre:?}"))
        };
        assert_eq!(get("A-WALL", false).kind, AssignKind::Wall);
        assert_eq!(get("家具", false).kind, AssignKind::Furniture);
        assert_eq!(get("S-COLUMN", false).kind, AssignKind::Column);
        assert_eq!(get("标注", false).kind, AssignKind::Ignore);
        assert_eq!(get("门窗", false).kind, AssignKind::DoorWindow);
        assert_eq!(get("M0921", true).kind, AssignKind::DoorWindow);
        assert!(pre.iter().all(|a| !a.confirmed));
        assert_eq!(AssignKind::Wall.label(), "墙体");
        assert_eq!(AssignKind::Furniture.label(), "家具");
    }

    #[test]
    fn preselect_brick_masonry_walls_beta32() {
        // beta.32 预选同步：砖/砌体/填充墙/隔墙/内墙/外墙→Wall，
        // 混凝土墙仍 ConcreteWall，纯填充仍 Ignore
        let mut doc = make_doc();
        for (i, name) in [
            "砖墙",
            "砖砌体",
            "砌体",
            "填充墙",
            "隔墙",
            "内墙",
            "外墙",
            "混凝土填充墙",
            "剪力墙",
            "填充",
        ]
        .iter()
        .enumerate()
        {
            let y = 10000.0 + i as f64 * 1000.0;
            doc.primitives.push(line(name, 0.0, y, 3600.0, y));
            doc.primitives
                .push(line(name, 0.0, y + 240.0, 3600.0, y + 240.0));
        }
        let pre = preselect_assignments(&doc);
        let get = |name: &str| {
            pre.iter()
                .find(|a| a.name == name && !a.is_block)
                .unwrap_or_else(|| panic!("缺 {name}: {pre:?}"))
                .kind
        };
        for name in ["砖墙", "砖砌体", "砌体", "填充墙", "隔墙", "内墙", "外墙"] {
            assert_eq!(get(name), AssignKind::Wall, "{name}");
        }
        assert_eq!(get("混凝土填充墙"), AssignKind::ConcreteWall);
        assert_eq!(get("剪力墙"), AssignKind::ConcreteWall);
        assert_eq!(get("填充"), AssignKind::Ignore);
        // 标签别名同步
        for label in ["砖墙", "砌体墙", "填充墙", "隔墙", "内墙", "外墙"] {
            assert_eq!(AssignKind::from_label(label), AssignKind::Wall, "{label}");
        }
        // 填充墙双线几何可识别为墙候选且非混凝土墙（未被填充排除）
        let cands = detect_geometry_candidates(&doc);
        let fill_wall: Vec<_> = cands
            .iter()
            .filter(|c| c.kind == GeoKind::Wall && c.layer == "填充墙")
            .collect();
        assert_eq!(fill_wall.len(), 1, "{cands:?}");
        assert!(!fill_wall[0].is_concrete_wall);
    }

    #[test]
    fn assigned_filtering() {
        let doc = make_doc();
        // 无指认 / 全未确认：等同普通识别（家具平行线候选也在）
        let plain = detect_geometry_candidates(&doc);
        assert_eq!(
            detect_geometry_candidates_assigned(&doc, &[]).len(),
            plain.len()
        );
        let pre = preselect_assignments(&doc);
        assert_eq!(
            detect_geometry_candidates_assigned(&doc, &pre).len(),
            plain.len()
        );
        assert!(
            plain
                .iter()
                .any(|c| c.kind == GeoKind::Wall && c.layer == "家具"),
            "{plain:?}"
        );

        // 全部确认预选：家具墙候选被排除，真墙/柱/门保留
        let confirmed: Vec<LayerAssignment> = pre
            .iter()
            .cloned()
            .map(|mut a| {
                a.confirmed = true;
                a
            })
            .collect();
        let out = detect_geometry_candidates_assigned(&doc, &confirmed);
        let walls: Vec<_> = out.iter().filter(|c| c.kind == GeoKind::Wall).collect();
        assert_eq!(walls.len(), 1, "{out:?}");
        assert_eq!(walls[0].layer, "A-WALL");
        assert_eq!(
            out.iter().filter(|c| c.kind == GeoKind::Column).count(),
            1,
            "{out:?}"
        );
        let doors: Vec<_> = out.iter().filter(|c| c.kind == GeoKind::Door).collect();
        assert_eq!(doors.len(), 1, "{out:?}");
        assert_eq!(doors[0].spec_code.as_deref(), Some("M0921"));

        // 只确认墙图层：未指认图层/图块的柱、门一律排除
        let only_wall = vec![LayerAssignment {
            name: "A-WALL".into(),
            is_block: false,
            kind: AssignKind::Wall,
            confirmed: true,
        }];
        let out = detect_geometry_candidates_assigned(&doc, &only_wall);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].kind, GeoKind::Wall);

        // 用户改指认：把 A-WALL 指认为忽略 → 墙候选也排除
        let ignore_wall = vec![LayerAssignment {
            name: "A-WALL".into(),
            is_block: false,
            kind: AssignKind::Ignore,
            confirmed: true,
        }];
        assert!(detect_geometry_candidates_assigned(&doc, &ignore_wall).is_empty());
    }

    #[test]
    fn concrete_wall_preselect_and_assigned_flag() {
        // beta.29：剪力墙/核心筒/SHEAR 预选混凝土墙，普通 WALL 仍墙体
        let mut doc = make_doc();
        doc.primitives
            .push(line("剪力墙", 0.0, 4000.0, 3600.0, 4000.0));
        doc.primitives
            .push(line("剪力墙", 0.0, 4200.0, 3600.0, 4200.0));
        doc.primitives
            .push(line("S-SHEAR", 0.0, 6000.0, 3600.0, 6000.0));
        doc.primitives
            .push(line("S-SHEAR", 0.0, 6200.0, 3600.0, 6200.0));
        let pre = preselect_assignments(&doc);
        let get = |name: &str| {
            pre.iter()
                .find(|a| a.name == name && !a.is_block)
                .unwrap_or_else(|| panic!("缺 {name}: {pre:?}"))
                .kind
        };
        assert_eq!(get("剪力墙"), AssignKind::ConcreteWall);
        assert_eq!(get("S-SHEAR"), AssignKind::ConcreteWall);
        assert_eq!(get("A-WALL"), AssignKind::Wall);
        assert_eq!(AssignKind::ConcreteWall.label(), "混凝土墙");
        assert_eq!(AssignKind::from_label("混凝土墙"), AssignKind::ConcreteWall);
        assert_eq!(AssignKind::all().len(), 8);
        assert!(AssignKind::all().contains(&AssignKind::ConcreteWall));

        // 未确认：名称预判标志已区分（剪力墙候选 is_concrete_wall）
        let plain = detect_geometry_candidates_assigned(&doc, &pre);
        let cw: Vec<_> = plain
            .iter()
            .filter(|c| c.kind == GeoKind::Wall && c.is_concrete_wall)
            .collect();
        assert_eq!(cw.len(), 2, "{plain:?}");
        assert!(
            cw.iter()
                .all(|c| c.layer == "剪力墙" || c.layer == "S-SHEAR")
        );
        assert!(
            plain
                .iter()
                .any(|c| c.layer == "A-WALL" && !c.is_concrete_wall),
            "{plain:?}"
        );

        // 确认预选：混凝土墙候选保留且标志为真，普通墙为假
        let confirmed: Vec<LayerAssignment> = pre
            .iter()
            .cloned()
            .map(|mut a| {
                a.confirmed = true;
                a
            })
            .collect();
        let out = detect_geometry_candidates_assigned(&doc, &confirmed);
        assert_eq!(
            out.iter()
                .filter(|c| c.kind == GeoKind::Wall && c.is_concrete_wall)
                .count(),
            2,
            "{out:?}"
        );

        // 用户改指认覆盖名称预判：剪力墙层改指认普通墙 → 标志清零；
        // A-WALL 改指认混凝土墙 → 标志置真
        let swapped = vec![
            LayerAssignment {
                name: "剪力墙".into(),
                is_block: false,
                kind: AssignKind::Wall,
                confirmed: true,
            },
            LayerAssignment {
                name: "A-WALL".into(),
                is_block: false,
                kind: AssignKind::ConcreteWall,
                confirmed: true,
            },
        ];
        let out = detect_geometry_candidates_assigned(&doc, &swapped);
        let shear = out.iter().find(|c| c.layer == "剪力墙").unwrap();
        assert!(!shear.is_concrete_wall, "{out:?}");
        let awall = out.iter().find(|c| c.layer == "A-WALL").unwrap();
        assert!(awall.is_concrete_wall, "{out:?}");
        // 未指认的 S-SHEAR 墙候选被排除
        assert!(out.iter().all(|c| c.layer != "S-SHEAR"), "{out:?}");
    }
    #[test]
    fn beta34_suspicious_and_structural_wall_defaults() {
        let wall = |layer: &str| GeoCandidate {
            kind: GeoKind::Wall,
            confidence: 0.9,
            length_m: 3.0,
            width_m: 0.2,
            layer: layer.into(),
            ..Default::default()
        };
        assert!(is_structural_reference_layer("S-WALL"));
        assert!(is_structural_reference_layer(
            "S-1#楼-5层楼面~13层楼面-2023$0$WALL"
        ));
        assert!(is_structural_reference_layer("参照$0$S-核心筒"));
        assert!(!is_structural_reference_layer("A-WALL"));
        assert!(is_suspicious_wall_layer("EVTR"));
        assert!(is_suspicious_wall_layer("看线"));
        assert!(is_suspicious_wall_layer("电梯井"));
        // 有明确墙层：EVTR/看线/其他层墙默认不勾，S- 待指认不勾，真墙保留
        let cands = vec![
            wall("A-WALL"),
            wall("EVTR"),
            wall("看线"),
            wall("S-WALL"),
            wall("0"),
        ];
        let mut checked = vec![true; cands.len()];
        let report = apply_suspicious_wall_defaults(&cands, &mut checked, &Default::default());
        assert_eq!(checked, vec![true, false, false, false, false]);
        assert!(report.has_explicit_wall_layer);
        assert_eq!(report.unchecked_suspicious, 3);
        assert_eq!(report.unchecked_structural, 1);
        // 无明确墙层：非墙层几何墙不一刀切，但 S- 仍待指认
        let cands = vec![wall("EVTR"), wall("S-墙")];
        let mut checked = vec![true, true];
        let report = apply_suspicious_wall_defaults(&cands, &mut checked, &Default::default());
        assert_eq!(checked, vec![true, false]);
        assert!(!report.has_explicit_wall_layer);
        // 用户确认指认 S- 层为墙后尊重指认
        let cands = vec![wall("A-WALL"), wall("S-WALL")];
        let mut checked = vec![true, true];
        let confirmed: std::collections::HashSet<String> =
            ["S-WALL".to_string()].into_iter().collect();
        apply_suspicious_wall_defaults(&cands, &mut checked, &confirmed);
        assert_eq!(checked, vec![true, true]);
        // beta.5：带排除原因者即使无明确墙层也默认不勾
        let mut excluded = wall("STAIR");
        excluded.exclusion_reason = Some("楼梯图层默认排除".into());
        let cands = vec![excluded];
        let mut checked = vec![true];
        apply_suspicious_wall_defaults(&cands, &mut checked, &Default::default());
        assert_eq!(checked, vec![false]);
    }

    #[test]
    fn beta5_assigned_confirmed_clears_exclusion() {
        // EVTR 双线默认排除；用户确认指认为墙体后清除排除、
        // 材质砌体、置信恢复到默认勾选线以上
        let mut doc = make_doc();
        doc.primitives
            .push(line("EVTR", 0.0, 6000.0, 1500.0, 6000.0));
        doc.primitives
            .push(line("EVTR", 0.0, 6200.0, 1500.0, 6200.0));
        let cands = detect_geometry_candidates(&doc);
        let evtr = cands
            .iter()
            .find(|c| c.kind == GeoKind::Wall && c.layer == "EVTR")
            .unwrap_or_else(|| panic!("EVTR 候选缺失: {cands:?}"));
        assert!(evtr.exclusion_reason.is_some(), "{evtr:?}");
        let confirmed = vec![LayerAssignment {
            name: "EVTR".into(),
            is_block: false,
            kind: AssignKind::Wall,
            confirmed: true,
        }];
        let out = detect_geometry_candidates_assigned(&doc, &confirmed);
        let evtr = out
            .iter()
            .find(|c| c.kind == GeoKind::Wall && c.layer == "EVTR")
            .unwrap_or_else(|| panic!("指认后 EVTR 缺失: {out:?}"));
        assert!(evtr.exclusion_reason.is_none(), "{evtr:?}");
        assert_eq!(evtr.material_class, WallMaterialClass::Masonry);
        assert!(evtr.material_basis.contains("已确认指认"), "{evtr:?}");
        assert!(evtr.confidence >= 0.6, "{evtr:?}");
    }
}
