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
}
