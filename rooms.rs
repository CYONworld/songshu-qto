//! 房间联动（beta.5）：一个房间闭合环（面积 + 周长量测）一次生成
//! 地面 / 踢脚 / 墙面三行公式，层高、踢脚高引用工程参数，改参数三行联动。

use crate::{CalcRow, MeasureKind, MeasurementRecord, Specialty};
use serde::{Deserialize, Serialize};

/// 房间联动输入。面积/周长为闭合环量测（公式引用其变量 id，保持追溯）；
/// 高度用表达式引用工程参数，数值仅作生成时预览（可不传）。
#[derive(Debug, Clone)]
pub struct RoomLinkInput {
    /// 房间名，如 "客厅"；三行名称为「客厅地面/客厅踢脚线/客厅墙面」
    pub room_name: String,
    /// 房间闭合环面积量测（Area 类）
    pub area_measurement: MeasurementRecord,
    /// 房间闭合环周长量测（Length 类）
    pub perimeter_measurement: MeasurementRecord,
    /// 楼层（写入三行 floor 字段，汇总按楼层用），可空
    pub floor: String,
    /// 层高表达式，默认工程参数「层高」
    pub storey_height_expr: String,
    /// 踢脚高表达式，默认工程参数「踢脚高」
    pub skirting_height_expr: String,
    /// 门洞总宽（m）：踢脚线按周长扣门洞宽；0 = 不扣
    pub door_width_m: f64,
    /// 墙面扣洞口面积量测（门窗洞口，Area 类），可空
    pub wall_opening_measurement: Option<MeasurementRecord>,
    /// 层高数值（m），仅预览墙面量；None 时预览为 None
    pub storey_height_m: Option<f64>,
    /// 踢脚高数值（m），仅预览踢脚量
    pub skirting_height_m: Option<f64>,
}

impl RoomLinkInput {
    pub fn new(
        room_name: impl Into<String>,
        area_measurement: MeasurementRecord,
        perimeter_measurement: MeasurementRecord,
    ) -> Self {
        Self {
            room_name: room_name.into(),
            area_measurement,
            perimeter_measurement,
            floor: String::new(),
            storey_height_expr: "层高".into(),
            skirting_height_expr: "踢脚高".into(),
            door_width_m: 0.0,
            wall_opening_measurement: None,
            storey_height_m: None,
            skirting_height_m: None,
        }
    }
}

/// 房间三行生成结果（含数值预览；预览依赖传入的高度数值，公式本身引用参数）。
#[derive(Debug, Clone)]
pub struct RoomRowsResult {
    /// [地面, 踢脚线, 墙面] 三行（装修专业，来源追溯到闭合环量测）
    pub rows: Vec<CalcRow>,
    pub floor_area_m2: f64,
    pub skirting_area_m2: Option<f64>,
    pub wall_area_m2: Option<f64>,
}

/// 由房间闭合环生成地面/踢脚/墙面三行公式数据：
/// - 地面：`面积id[房间面积]`（m²）
/// - 踢脚：`MAX(0,(周长id[房间周长]-门洞宽[扣门洞宽])*踢脚高[踢脚高])`
///   （m²，门洞宽为 0 时不扣；下限 0 防门洞宽超周长出负量）
/// - 墙面：`MAX(0,周长id[房间周长]*层高[层高]-洞口id[扣洞口:…])`
///   （m²，下限 0 防洞口超墙面出负量）
pub fn build_room_rows(level: u8, input: &RoomLinkInput) -> Result<RoomRowsResult, String> {
    let room = input.room_name.trim();
    if room.is_empty() {
        return Err("房间名不能为空".into());
    }
    if input.area_measurement.kind != MeasureKind::Area {
        return Err(format!(
            "房间面积量测 {} 不是面积类",
            input.area_measurement.id
        ));
    }
    if input.perimeter_measurement.kind != MeasureKind::Length {
        return Err(format!(
            "房间周长量测 {} 不是长度类",
            input.perimeter_measurement.id
        ));
    }
    if let Some(op) = &input.wall_opening_measurement {
        if op.kind != MeasureKind::Area {
            return Err(format!("墙面洞口量测 {} 不是面积类", op.id));
        }
    }
    let storey_expr = input.storey_height_expr.trim();
    let skirting_expr = input.skirting_height_expr.trim();
    if storey_expr.is_empty() || skirting_expr.is_empty() {
        return Err("层高/踢脚高表达式不能为空（默认引用工程参数「层高」/「踢脚高」）".into());
    }
    if !input.door_width_m.is_finite() || input.door_width_m < 0.0 {
        return Err("门洞总宽必须为非负有限数".into());
    }

    let area = &input.area_measurement;
    let peri = &input.perimeter_measurement;
    let floor_note = format!("房间闭合环联动（{}）", area.label);

    let mut floor_row = CalcRow::item_from_measurement(
        level,
        Specialty::Decoration,
        format!("{room}地面"),
        format!("{}[房间面积:{}]", area.id, short(&area.label)),
        "m²",
        floor_note.clone(),
        area,
    );

    let skirting_base = if input.door_width_m > 0.0 {
        format!(
            "({}[房间周长:{}]-{}[扣门洞宽])",
            peri.id,
            short(&peri.label),
            fmt_num(input.door_width_m)
        )
    } else {
        format!("{}[房间周长:{}]", peri.id, short(&peri.label))
    };
    let mut skirting_row = CalcRow::item_from_measurement(
        level,
        Specialty::Decoration,
        format!("{room}踢脚线"),
        format!("MAX(0,{skirting_base}*{skirting_expr}[踢脚高])"),
        "m²",
        format!("房间闭合环联动（{}）", peri.label),
        peri,
    );

    let mut wall_formula = format!(
        "{}[房间周长:{}]*{}[层高]",
        peri.id,
        short(&peri.label),
        storey_expr
    );
    if let Some(op) = &input.wall_opening_measurement {
        wall_formula = format!("({wall_formula}-{}[扣洞口:{}])", op.id, short(&op.label));
    }
    let wall_formula = format!("MAX(0,{wall_formula})");
    let mut wall_row = CalcRow::item_from_measurement(
        level,
        Specialty::Decoration,
        format!("{room}墙面"),
        wall_formula,
        "m²",
        format!("房间闭合环联动（{}）", peri.label),
        peri,
    );

    // 名称/特征区分面积口径：地面/踢脚/墙面均 m²，墙面非墙体体积（墙按 m³）
    floor_row.item_feature = "地面按面积 m² 结算".into();
    skirting_row.item_feature = "踢脚线按面积 m² 结算".into();
    wall_row.item_feature = "墙面抹灰/涂料按面积 m² 结算，扣门窗洞口；非墙体体积".into();
    wall_row
        .note
        .push_str("；墙面按面积 m² 结算，墙体本身按体积 m³、门窗按规格以樘计量");
    for row in [&mut floor_row, &mut skirting_row, &mut wall_row] {
        row.floor = input.floor.trim().to_string();
    }

    let skirting_area = input
        .skirting_height_m
        .map(|h| (peri.raw_value - input.door_width_m).max(0.0) * h);
    let wall_area = input.storey_height_m.map(|h| {
        (peri.raw_value * h
            - input
                .wall_opening_measurement
                .as_ref()
                .map(|op| op.raw_value)
                .unwrap_or(0.0))
        .max(0.0)
    });

    Ok(RoomRowsResult {
        rows: vec![floor_row, skirting_row, wall_row],
        floor_area_m2: area.raw_value,
        skirting_area_m2: skirting_area,
        wall_area_m2: wall_area,
    })
}

fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn short(label: &str) -> String {
    let cleaned: String = label
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | '【' | '】'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() > 24 {
        format!("{}…", trimmed.chars().take(24).collect::<String>())
    } else if trimmed.is_empty() {
        "闭合环".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 房间三行在结果中的下标约定（地面/踢脚/墙面），供界面定位。
pub const ROOM_ROW_FLOOR: usize = 0;
pub const ROOM_ROW_SKIRTING: usize = 1;
pub const ROOM_ROW_WALL: usize = 2;

/// 汇总用：判断一行是否房间联动生成（备注标记），界面可据此成组展示。
pub fn is_room_linked_row(row: &CalcRow) -> bool {
    row.note.contains("房间闭合环联动")
}

/// 房间覆盖率警告阈值：房间净面积合计 / 建筑面积估算低于此值
/// 提示漏房间（墙线未闭合/开放空间未求面/只识别了部分平面）。
pub const ROOM_COVERAGE_WARN_THRESHOLD: f64 = 0.60;

/// 房名噪声判定（beta.27）：图纸文字里混入的轴线/设备/门窗编号
/// 不是房名，如 `F`、`S`、`DT9`、`FM1`、`M0921`、纯数字尺寸、
/// 标高/图例/大样等标注词。`WC`/`KTV` 等约定俗成的房间缩写保留；
/// 含中文的正常房名（客厅/门厅/卫生间…）保留。
pub fn is_room_name_noise(name: &str) -> bool {
    let t = name.trim();
    if t.is_empty() || t.chars().count() > 24 {
        return true;
    }
    // 单字中文（丙/上/下等标注字）不是房名
    if t.chars().count() == 1 {
        return true;
    }
    // 纯 ASCII 编号：字母段 + 可选分隔 + 数字段（F/S/DT9/FM1/M1/A101）
    let up = t.to_ascii_uppercase();
    if t.is_ascii()
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_/.".contains(c))
        && t.chars().any(|c| c.is_ascii_alphabetic())
    {
        return !matches!(up.as_str(), "WC" | "KTV");
    }
    // 纯数字/标点/单位（尺寸、标高数值）
    let has_cjk = t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    if !has_cjk
        && t.chars()
            .all(|c| c.is_ascii_digit() || ".,+-±:：/×xX*()（）mM²㎡ ".contains(c))
    {
        return true;
    }
    const ANNO_WORDS: &[&str] = &[
        "标高",
        "比例",
        "轴线",
        "轴网",
        "图名",
        "图框",
        "详图",
        "大样",
        "节点",
        "剖面",
        "立面",
        "平面图",
        "说明",
        "备注",
        "标注",
        "引注",
        "尺寸",
        "做法",
        "材料",
        "墙厚",
        "层高",
        "净高",
        "天窗",
        "门窗",
        "门洞",
        "窗洞",
        "窗户",
        "窗台",
        "高度",
        "算起",
        "调整",
        "加厚",
        "完成面",
    ];
    if ANNO_WORDS.iter().any(|w| t.contains(w)) {
        return true;
    }
    // 门/窗类构件文字不作房名；门厅/门廊/门房/门卫等复合房名保留
    const ROOM_COMPOUNDS_WITH_DOOR: &[&str] = &["门厅", "门廊", "门房", "门卫"];
    (t.contains('门') || t.contains('窗'))
        && !ROOM_COMPOUNDS_WITH_DOOR.iter().any(|w| t.contains(w))
}

/// 房间覆盖率自检结果（数据层，app 据此提示/着色）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomCoverageCheck {
    pub room_count: usize,
    /// 房间净面积合计（m²）
    pub room_net_area_m2: f64,
    /// 图幅建筑面积估算（m²，如外墙包围盒面积）；无估算为 None
    #[serde(default)]
    pub estimated_building_area_m2: Option<f64>,
    /// 覆盖率 = 房间净面积 / 建筑面积估算；无估算为 None
    #[serde(default)]
    pub coverage_ratio: Option<f64>,
    /// 警告阈值（默认 [`ROOM_COVERAGE_WARN_THRESHOLD`]）
    pub threshold: f64,
    /// 覆盖率 <60%（或 >105% 疑似重叠/估算偏小）时的警告文案
    #[serde(default)]
    pub warning: Option<String>,
}

/// 房间覆盖率自检：房间净面积合计与图幅建筑面积估算之比。
/// 低于 60% 产生警告（漏房间/未闭合/开放空间未求面，或建筑
/// 面积估算偏大）；高于 105% 同样警告（房间重叠重复计量或
/// 估算偏小）。无建筑面积估算时不判（`warning=None`），
/// 不拿图框面积冒充建筑面积。
pub fn check_room_coverage(
    room_areas_m2: &[f64],
    estimated_building_area_m2: Option<f64>,
) -> RoomCoverageCheck {
    let room_net_area_m2: f64 = room_areas_m2
        .iter()
        .filter(|a| a.is_finite() && **a > 0.0)
        .sum();
    coverage_check(
        room_net_area_m2,
        room_areas_m2.len(),
        estimated_building_area_m2,
    )
}

fn coverage_check(
    room_net_area_m2: f64,
    room_count: usize,
    estimated_building_area_m2: Option<f64>,
) -> RoomCoverageCheck {
    let estimate = estimated_building_area_m2.filter(|a| a.is_finite() && *a > 0.0);
    let coverage_ratio = estimate.map(|a| room_net_area_m2 / a);
    let count_txt = if room_count > 0 {
        format!("（{room_count} 间）")
    } else {
        String::new()
    };
    let warning = match (estimate, coverage_ratio) {
        (Some(building), Some(ratio)) if ratio < ROOM_COVERAGE_WARN_THRESHOLD => Some(format!(
            "房间覆盖率自检：房间净面积合计 {room_net_area_m2:.2}m²{count_txt}仅为图幅建筑面积估算 {building:.2}m² 的 {:.1}%，低于 60%——可能漏房间（墙线未闭合/开放空间未求面/只识别了部分平面）或建筑面积估算偏大，请复核房间识别完整性",
            ratio * 100.0
        )),
        (Some(building), Some(ratio)) if ratio > 1.05 => Some(format!(
            "房间覆盖率自检：房间净面积合计 {room_net_area_m2:.2}m²{count_txt}为图幅建筑面积估算 {building:.2}m² 的 {:.1}%，超过 105%——可能房间重叠重复计量或建筑面积估算偏小，请复核",
            ratio * 100.0
        )),
        _ => None,
    };
    RoomCoverageCheck {
        room_count,
        room_net_area_m2,
        estimated_building_area_m2: estimate,
        coverage_ratio,
        threshold: ROOM_COVERAGE_WARN_THRESHOLD,
        warning,
    }
}

/// 覆盖率警告文案快捷入口（无警告/无估算返回 None）。
pub fn room_coverage_warning(
    room_net_area_m2: f64,
    estimated_building_area_m2: Option<f64>,
) -> Option<String> {
    coverage_check(room_net_area_m2, 0, estimated_building_area_m2).warning
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum RoomRowKind {
    Floor,
    Skirting,
    Wall,
}

impl RoomRowKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Floor => "地面",
            Self::Skirting => "踢脚线",
            Self::Wall => "墙面",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::default_parameters;
    use crate::{ProjectDoc, evaluate_tree};

    fn meas(id: &str, kind: MeasureKind, value: f64, unit: &str, label: &str) -> MeasurementRecord {
        MeasurementRecord {
            id: id.into(),
            drawing_id: "D01".into(),
            layer: "ROOM".into(),
            kind,
            raw_value: value,
            unit: unit.into(),
            label: label.into(),
        }
    }

    #[test]
    fn room_loop_generates_three_linked_rows() {
        let area = meas(
            "D01_M101",
            MeasureKind::Area,
            22.68,
            "m²",
            "D01 / ROOM / 闭合#1 / 面积",
        );
        let peri = meas(
            "D01_M102",
            MeasureKind::Length,
            19.2,
            "m",
            "D01 / ROOM / 闭合#1 / 周长",
        );
        let opening = meas("D01_M110", MeasureKind::Area, 3.78, "m²", "客厅门窗洞口");
        let mut input = RoomLinkInput::new("客厅", area.clone(), peri.clone());
        input.floor = "一层".into();
        input.door_width_m = 0.9;
        input.wall_opening_measurement = Some(opening.clone());
        input.storey_height_m = Some(3.0);
        input.skirting_height_m = Some(0.1);

        let res = build_room_rows(2, &input).unwrap();
        assert_eq!(res.rows.len(), 3);
        assert_eq!(res.rows[ROOM_ROW_FLOOR].name, "客厅地面");
        assert_eq!(res.rows[ROOM_ROW_SKIRTING].name, "客厅踢脚线");
        assert_eq!(res.rows[ROOM_ROW_WALL].name, "客厅墙面");
        assert!(res.rows.iter().all(|r| r.floor == "一层" && r.unit == "m²"));
        assert!(res.rows.iter().all(|r| r.item_feature.contains("m²")));
        assert!(res.rows[ROOM_ROW_WALL].item_feature.contains("非墙体体积"));
        assert!(res.rows.iter().all(is_room_linked_row));
        assert!(
            res.rows[ROOM_ROW_FLOOR]
                .formula
                .starts_with("D01_M101[房间面积:"),
            "{}",
            res.rows[0].formula
        );
        assert!(
            res.rows[ROOM_ROW_SKIRTING]
                .formula
                .contains("-0.9[扣门洞宽]"),
            "{}",
            res.rows[1].formula
        );
        assert!(
            res.rows[ROOM_ROW_SKIRTING]
                .formula
                .contains("*踢脚高[踢脚高]")
        );
        assert!(
            res.rows[ROOM_ROW_WALL].formula.contains("*层高[层高]"),
            "{}",
            res.rows[2].formula
        );
        assert!(
            res.rows[ROOM_ROW_WALL]
                .formula
                .contains("-D01_M110[扣洞口:"),
            "{}",
            res.rows[2].formula
        );
        assert_eq!(res.floor_area_m2, 22.68);
        assert!((res.skirting_area_m2.unwrap() - 1.83).abs() < 1e-9);
        assert!((res.wall_area_m2.unwrap() - 53.82).abs() < 1e-9);

        // 三行公式引用参数可求值；改层高参数墙面联动
        let mut doc = ProjectDoc {
            rows: res.rows.clone(),
            measurements: vec![area, peri, opening],
            parameters: default_parameters(),
            ..Default::default()
        };
        let evals = evaluate_tree(&doc);
        assert!((evals[0].subtotal.clone().unwrap() - 22.68).abs() < 1e-9);
        assert!((evals[1].subtotal.clone().unwrap() - 1.83).abs() < 1e-9);
        assert!((evals[2].subtotal.clone().unwrap() - 53.82).abs() < 1e-9);
        doc.set_parameter("层高", 3.3).unwrap();
        let evals = evaluate_tree(&doc);
        assert!(
            (evals[2].subtotal.clone().unwrap() - 59.58).abs() < 1e-9,
            "{:?}",
            evals[2].subtotal
        );
    }

    #[test]
    fn room_input_validation() {
        let area = meas("D01_M101", MeasureKind::Length, 5.0, "m", "x");
        let peri = meas("D01_M102", MeasureKind::Length, 19.2, "m", "y");
        assert!(build_room_rows(1, &RoomLinkInput::new("客厅", area, peri.clone())).is_err());
        let area = meas("D01_M101", MeasureKind::Area, 22.68, "m²", "x");
        assert!(build_room_rows(1, &RoomLinkInput::new(" ", area, peri)).is_err());
    }

    #[test]
    fn room_wall_skirting_formulas_floor_zero() {
        // 洞口/门洞宽超量时墙面/踢脚公式 MAX(0,...) 下限 0、预览不为负
        let area = meas("D01_M101", MeasureKind::Area, 12.0, "m²", "面积");
        let peri = meas("D01_M102", MeasureKind::Length, 4.0, "m", "周长");
        let opening = meas("D01_M110", MeasureKind::Area, 99.0, "m²", "洞口");
        let mut input = RoomLinkInput::new("客厅", area, peri);
        input.door_width_m = 99.0;
        input.wall_opening_measurement = Some(opening);
        input.storey_height_m = Some(3.0);
        input.skirting_height_m = Some(0.1);
        let res = build_room_rows(2, &input).unwrap();
        assert!(res.rows[ROOM_ROW_SKIRTING].formula.starts_with("MAX(0,"));
        assert!(res.rows[ROOM_ROW_WALL].formula.starts_with("MAX(0,"));
        assert_eq!(res.skirting_area_m2, Some(0.0));
        assert_eq!(res.wall_area_m2, Some(0.0));
    }

    #[test]
    fn room_name_noise_and_coverage_check() {
        // 房名噪声：轴线/设备/门窗编号不是房名
        for t in [
            "F", "S", "DT9", "FM1", "M0921", "C1515", "A101", "3600", "标高", "天窗",
        ] {
            assert!(is_room_name_noise(t), "{t} 应为噪声");
        }
        for t in ["客厅", "卧室", "门厅", "卫生间", "WC", "房间1", "办公室"] {
            assert!(!is_room_name_noise(t), "{t} 应保留");
        }
        // 覆盖率 <60% 警告；≥60% 不警告；无估算不判
        let low = check_room_coverage(&[20.0, 15.0], Some(100.0));
        assert_eq!(low.room_count, 2);
        assert!((low.coverage_ratio.unwrap() - 0.35).abs() < 1e-9);
        let w = low.warning.expect("35% 应警告");
        assert!(w.contains("35.0%") && w.contains("低于 60%"), "{w}");
        let ok = check_room_coverage(&[40.0, 35.0], Some(100.0));
        assert!(ok.warning.is_none(), "{:?}", ok.warning);
        let edge = check_room_coverage(&[60.0], Some(100.0));
        assert!(edge.warning.is_none(), "恰 60% 不警告");
        let none = check_room_coverage(&[10.0], None);
        assert!(none.coverage_ratio.is_none() && none.warning.is_none());
        // >105% 疑似重叠同样警告
        let over = check_room_coverage(&[120.0], Some(100.0));
        assert!(over.warning.is_some_and(|w| w.contains("105%")));
        assert!(room_coverage_warning(30.0, Some(100.0)).is_some());
        assert!(room_coverage_warning(80.0, Some(100.0)).is_none());
    }
}
