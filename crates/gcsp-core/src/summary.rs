//! 工程量汇总聚合（beta.5）：按楼层 / 专业 / 清单项聚合计算行工程量。
//!
//! 只统计明细行（Item）求值成功的工程量；不同单位永不相加（键中含单位）。
//! 汇总子行（逐间明细，见 [`crate::SUMMARY_DETAIL_MARK`]）与勾
//! 「不计入总量」（`exclude_from_total`，beta.7）的行不参与聚合
//! （统一口径 [`crate::counts_toward_total`]）：
//! 同组汇总行已含子行之和且是结算行，子行同计即双计（beta.31 C1）；
//! 子行仍在计算书/审计表附表中逐间列示。子行公式出错会经汇总行
//! 引用传导为汇总行求值错误，不会静默丢失。
//! 楼层取值顺序：行 `floor` 字段 → 来源量测所属图纸的 `floor` →「未分楼层」。
//! beta.8 多计算表：`summarize*` 全部表行一并计入（不计行沿用
//! [`crate::counts_toward_total`] 排除）；[`summarize_sheet`] 只汇总
//! 指定表，各表之和 = 全表汇总。行归属取 effective sheet_id
//! （未 ensure 的 doc 口径见 [`crate::sheets`]）。

use crate::{EvalRowOutput, ProjectDoc, RowKind, Specialty, counts_toward_total, evaluate_tree};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// 未标注楼层时的占位名。
pub const UNASSIGNED_FLOOR: &str = "未分楼层";

/// 聚合维度。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum SummaryDimension {
    /// 按楼层（+单位）
    Floor,
    /// 按专业（+单位）
    Specialty,
    /// 按清单项：项目编码 + 名称 + 特征 + 单位（清单 sheet 数据来源）
    ListItem,
    /// 按楼层 + 专业（+单位）
    FloorSpecialty,
    /// 按楼层 + 清单项
    FloorListItem,
}

impl SummaryDimension {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Floor => "按楼层",
            Self::Specialty => "按专业",
            Self::ListItem => "按清单项",
            Self::FloorSpecialty => "按楼层+专业",
            Self::FloorListItem => "按楼层+清单项",
        }
    }
}

/// 一条聚合结果。未参与聚合的键字段为空串。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SummaryEntry {
    pub floor: String,
    /// 专业（维度含专业时为专业名，否则为空）
    pub specialty: Option<Specialty>,
    /// 清单项目编码（维度含清单项时）
    pub item_code: String,
    /// 清单项名称（维度含清单项时）
    pub item_name: String,
    /// 项目特征（维度含清单项时；行未填特征时回退备注）
    pub item_feature: String,
    pub unit: String,
    /// 合计工程量（已按工程 total_decimals 舍入的各行小计之和）
    pub quantity: f64,
    /// 参与聚合的明细行数
    pub row_count: usize,
    /// 求值失败未计入的行数（同键内）
    pub error_row_count: usize,
    /// 参与聚合的行下标（doc.rows 0-based），可反向定位
    pub row_indices: Vec<usize>,
}

impl SummaryEntry {
    /// 展示用键名，如「一层」/「土建」/「010401001 砌体墙」。
    pub fn key_label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.floor.is_empty() {
            parts.push(self.floor.clone());
        }
        if let Some(s) = self.specialty {
            parts.push(s.label().to_string());
        }
        if !self.item_name.is_empty() {
            if self.item_code.is_empty() {
                parts.push(self.item_name.clone());
            } else {
                parts.push(format!("{} {}", self.item_code, self.item_name));
            }
        }
        if parts.is_empty() {
            self.unit.clone()
        } else {
            parts.join(" / ")
        }
    }
}

/// 一行所属楼层：行字段优先，其次来源量测所属图纸楼层，最后「未分楼层」。
pub fn row_floor(doc: &ProjectDoc, row_index: usize) -> String {
    let Some(row) = doc.rows.get(row_index) else {
        return UNASSIGNED_FLOOR.to_string();
    };
    if !row.floor.trim().is_empty() {
        return row.floor.trim().to_string();
    }
    if let Some(mid) = &row.source_measurement_id {
        if let Some(meas) = doc.measurements.iter().find(|m| &m.id == mid) {
            if let Some(drawing) = doc.drawings.iter().find(|d| d.id == meas.drawing_id) {
                if !drawing.floor.trim().is_empty() {
                    return drawing.floor.trim().to_string();
                }
            }
        }
    }
    UNASSIGNED_FLOOR.to_string()
}

/// 按指定维度聚合全部计算表的行。结果按（楼层，专业，编码，名称，
/// 特征，单位）排序，「未分楼层」排在具体楼层之后。
pub fn summarize(doc: &ProjectDoc, dimension: SummaryDimension) -> Vec<SummaryEntry> {
    let evals = evaluate_tree(doc);
    summarize_with_evals(doc, dimension, &evals, None)
}

/// 只汇总指定计算表（beta.8）：sheet_id 空按当前表，未知 id 返回
/// 空。各表 [`summarize_sheet`] 之和 = [`summarize`] 全表汇总
/// （不计入总量/汇总子行在两者中同样排除）。
pub fn summarize_sheet(
    doc: &ProjectDoc,
    sheet_id: &str,
    dimension: SummaryDimension,
) -> Vec<SummaryEntry> {
    let evals = evaluate_tree(doc);
    let want = if sheet_id.trim().is_empty() {
        doc.effective_active_sheet_id()
    } else {
        sheet_id.trim().to_string()
    };
    summarize_with_evals(doc, dimension, &evals, Some(&want))
}

/// 同 [`summarize`]，但复用调用方已算好的求值结果（避免重复 evaluate_tree）；
/// `only_sheet` 为 Some 时只聚合该表（effective 归属）行。
fn summarize_with_evals(
    doc: &ProjectDoc,
    dimension: SummaryDimension,
    evals: &[EvalRowOutput],
    only_sheet: Option<&str>,
) -> Vec<SummaryEntry> {
    let sheet_ids = if only_sheet.is_some() {
        doc.effective_sheet_ids()
    } else {
        Vec::new()
    };
    // 键: (楼层排序键, 楼层, 专业序, 专业名, 编码, 名称, 特征, 单位)
    type Key = (u8, String, u8, String, String, String, String, String);
    let mut map: BTreeMap<Key, SummaryEntry> = BTreeMap::new();

    for (idx, (row, ev)) in doc.rows.iter().zip(evals.iter()).enumerate() {
        if let Some(want) = only_sheet {
            if sheet_ids[idx] != want {
                continue;
            }
        }
        // 汇总子行/不计入总量行不聚合（见模块头与 counts_toward_total）
        if !counts_toward_total(row) {
            continue;
        }
        let want_floor = matches!(
            dimension,
            SummaryDimension::Floor
                | SummaryDimension::FloorSpecialty
                | SummaryDimension::FloorListItem
        );
        let want_specialty = matches!(
            dimension,
            SummaryDimension::Specialty | SummaryDimension::FloorSpecialty
        );
        let want_item = matches!(
            dimension,
            SummaryDimension::ListItem | SummaryDimension::FloorListItem
        );

        let floor = if want_floor {
            row_floor(doc, idx)
        } else {
            String::new()
        };
        let specialty = if want_specialty {
            Some(row.specialty)
        } else {
            None
        };
        let (code, name, feature) = if want_item {
            let feature = if !row.item_feature.trim().is_empty() {
                row.item_feature.trim().to_string()
            } else {
                row.note.trim().to_string()
            };
            (
                row.item_code.trim().to_string(),
                row.name.trim().to_string(),
                feature,
            )
        } else {
            (String::new(), String::new(), String::new())
        };
        let unit = if row.unit.trim().is_empty() {
            "无单位".to_string()
        } else {
            row.unit.trim().to_string()
        };

        let floor_rank = if floor == UNASSIGNED_FLOOR { 1 } else { 0 };
        let spec_rank = match specialty {
            Some(Specialty::Civil) => 0,
            Some(Specialty::Mep) => 1,
            Some(Specialty::Decoration) => 2,
            Some(Specialty::Rebar) => 3,
            None => 0,
        };
        let key: Key = (
            floor_rank,
            floor.clone(),
            spec_rank,
            specialty.map(|s| s.label().to_string()).unwrap_or_default(),
            code.clone(),
            name.clone(),
            feature.clone(),
            unit.clone(),
        );
        let entry = map.entry(key).or_insert_with(|| SummaryEntry {
            floor,
            specialty,
            item_code: code,
            item_name: name,
            item_feature: feature,
            unit,
            quantity: 0.0,
            row_count: 0,
            error_row_count: 0,
            row_indices: Vec::new(),
        });
        match ev.subtotal {
            Ok(v) => {
                entry.quantity += v;
                entry.row_count += 1;
                entry.row_indices.push(idx);
            }
            Err(_) => entry.error_row_count += 1,
        }
    }
    map.into_values().collect()
}

pub fn summarize_by_floor(doc: &ProjectDoc) -> Vec<SummaryEntry> {
    summarize(doc, SummaryDimension::Floor)
}

pub fn summarize_by_specialty(doc: &ProjectDoc) -> Vec<SummaryEntry> {
    summarize(doc, SummaryDimension::Specialty)
}

pub fn summarize_by_list_item(doc: &ProjectDoc) -> Vec<SummaryEntry> {
    summarize(doc, SummaryDimension::ListItem)
}

/// 三个常用维度一次算齐（汇总页/导出用）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectSummary {
    pub by_floor: Vec<SummaryEntry>,
    pub by_specialty: Vec<SummaryEntry>,
    pub by_list_item: Vec<SummaryEntry>,
    /// 明细行总数
    pub item_row_count: usize,
    /// 求值失败的明细行数（未计入任何合计）
    pub error_row_count: usize,
}

pub fn summarize_all(doc: &ProjectDoc) -> ProjectSummary {
    let evals = evaluate_tree(doc);
    let (mut item_row_count, mut error_row_count) = (0usize, 0usize);
    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        if row.kind == RowKind::Item {
            item_row_count += 1;
            if ev.subtotal.is_err() {
                error_row_count += 1;
            }
        }
    }
    ProjectSummary {
        by_floor: summarize_with_evals(doc, SummaryDimension::Floor, &evals, None),
        by_specialty: summarize_with_evals(doc, SummaryDimension::Specialty, &evals, None),
        by_list_item: summarize_with_evals(doc, SummaryDimension::ListItem, &evals, None),
        item_row_count,
        error_row_count,
    }
}

/// 材质待指认墙体积合计（beta.6，Hardy 评审 2）：待指认段
/// 默认勾选进总计（量可见可核），但汇总/导出必须明示含
/// 待指认 X 段 Y m³，结算前须指认。口径：明细行（非汇总
/// 子行）单位 m³ 且段记录材质标签含「待核对」，或无段记录
/// 且行名含「材质待核对」且非抹灰行；段数按段 ID 去重
/// （无段 ID 的分组行只计行数，段数以生成警告/备注为准）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UnassignedMaterialTotals {
    pub segment_count: usize,
    pub row_count: usize,
    pub volume_m3: f64,
}

pub fn unassigned_material_totals_with_evals(
    doc: &ProjectDoc,
    evals: &[EvalRowOutput],
) -> UnassignedMaterialTotals {
    let mut totals = UnassignedMaterialTotals::default();
    let mut seg_ids = std::collections::HashSet::new();
    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        // 不计入总量/汇总子行的待指认量未进合计，警告文案「已计入
        // 下列合计」不得把它算进来（beta.7）
        if !counts_toward_total(row) || row.unit != "m³" {
            continue;
        }
        let seg_pending = row
            .seg
            .as_ref()
            .is_some_and(|seg| seg.material_label.contains("待核对"));
        let name_pending =
            row.seg.is_none() && row.name.contains("材质待核对") && !row.name.contains("抹灰");
        if !seg_pending && !name_pending {
            continue;
        }
        totals.row_count += 1;
        if let Some(seg) = &row.seg {
            if !seg.id.trim().is_empty() {
                seg_ids.insert(seg.id.clone());
            }
        }
        if let Ok(v) = ev.subtotal {
            if v.is_finite() {
                totals.volume_m3 += v;
            }
        }
    }
    totals.segment_count = seg_ids.len();
    totals
}

pub fn unassigned_material_totals(doc: &ProjectDoc) -> UnassignedMaterialTotals {
    unassigned_material_totals_with_evals(doc, &evaluate_tree(doc))
}

/// 汇总/导出明示文案：无待指认量时 None。
pub fn unassigned_material_warning(totals: &UnassignedMaterialTotals) -> Option<String> {
    if totals.row_count == 0 {
        return None;
    }
    let seg_txt = if totals.segment_count > 0 {
        format!("{}段", totals.segment_count)
    } else {
        format!("{}行（段数见计算书备注）", totals.row_count)
    };
    Some(format!(
        "⚠ 含材质待指认墙 {seg_txt} {:.3}m³（已计入下列合计、未计入砌体/混凝土分部，结算前须指认材质后重算）",
        totals.volume_m3
    ))
}

// ---- 汇总渲染缓存（beta.6）：内容哈希键 + 按维度缓存，供 app 虚拟化列表复用 ----

/// FNV-1a 64 位增量哈希（确定性、跨运行一致；仅作缓存键，非加密用途）。
struct Fnv1a(u64);

impl Fnv1a {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    fn str(&mut self, s: &str) {
        self.write(&(s.len() as u64).to_le_bytes());
        self.write(s.as_bytes());
        self.write(&[0xff]);
    }
    fn opt_str(&mut self, s: &Option<String>) {
        match s {
            Some(v) => {
                self.write(&[1]);
                self.str(v);
            }
            None => self.write(&[0]),
        }
    }
    fn f64(&mut self, v: f64) {
        self.write(&v.to_bits().to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.write(&v.to_le_bytes());
    }
}

/// 汇总输入内容哈希：只覆盖影响汇总结果的字段——
/// 计算行（类型/专业/变量名/名称/公式/系数/单位/备注/楼层/清单编码/特征/来源量测/不计入总量标志/所属表）、
/// 量测（id/图纸/值）、图纸（id/楼层）、工程参数（名/值）、小数位设置、
/// 计算表 id 清单与当前表（beta.8：行移表/切当前表改变变量作用域与
/// 空 sheet_id 行归属，必须失效；表名/文件夹不影响量，不进哈希）。
/// 项目名、锁定、核对状态、折叠、覆盖原因等不影响汇总的改动不会使缓存失效。
/// 确定性哈希（FNV-1a），同一内容跨运行同键；仅作缓存失效判断，
/// 极端碰撞时 app 可调用 [`SummaryCache::invalidate`] 强制刷新。
pub fn summary_content_hash(doc: &ProjectDoc) -> u64 {
    let mut h = Fnv1a::new();
    h.u64(doc.expr_decimals as u64);
    h.u64(doc.total_decimals as u64);
    h.u64(doc.rows.len() as u64);
    for row in &doc.rows {
        h.u64(match row.kind {
            RowKind::Group => 0,
            RowKind::Item => 1,
        });
        h.u64(row.specialty as u64);
        h.str(&row.var_name);
        h.str(&row.name);
        h.str(&row.formula);
        h.str(&row.count_expr);
        h.str(&row.unit);
        h.str(&row.note);
        h.str(&row.floor);
        h.str(&row.item_code);
        h.str(&row.item_feature);
        h.opt_str(&row.source_measurement_id);
        // 不计入总量标志影响聚合结果，必须进哈希（beta.7）；
        // 部位不影响汇总维度，不进哈希
        h.u64(row.exclude_from_total as u64);
        h.str(&row.sheet_id);
    }
    h.u64(doc.sheets.len() as u64);
    for sheet in &doc.sheets {
        h.str(&sheet.id);
    }
    h.str(&doc.active_sheet_id);
    h.u64(doc.measurements.len() as u64);
    for m in &doc.measurements {
        h.str(&m.id);
        h.str(&m.drawing_id);
        h.f64(m.raw_value);
    }
    h.u64(doc.drawings.len() as u64);
    for d in &doc.drawings {
        h.str(&d.id);
        h.str(&d.floor);
    }
    h.u64(doc.parameters.len() as u64);
    for p in &doc.parameters {
        h.str(&p.name);
        h.f64(p.value);
    }
    h.0
}

/// 汇总缓存：以 [`summary_content_hash`] 为键，内容未变时直接复用
/// 上次的 [`ProjectSummary`] 与各维度条目（返回引用、零拷贝），
/// 供 app 虚拟化列表每帧渲染时调用，避免重复 evaluate_tree + 聚合。
/// 内容变化（公式/量测/参数/楼层等汇总输入）时自动失效重算。
#[derive(Debug, Default)]
pub struct SummaryCache {
    key: Option<u64>,
    summary: Option<ProjectSummary>,
    by_dimension: HashMap<SummaryDimension, Vec<SummaryEntry>>,
    hits: u64,
    misses: u64,
}

impl SummaryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前缓存键（内容哈希）；从未计算或已失效时为 None。
    pub fn cached_key(&self) -> Option<u64> {
        self.key
    }

    /// 缓存是否与当前 doc 内容一致（不触发重算）。
    pub fn is_fresh(&self, doc: &ProjectDoc) -> bool {
        self.key == Some(summary_content_hash(doc))
    }

    /// 命中/未命中次数（诊断用：虚拟化渲染应以命中为主）。
    pub fn hits(&self) -> u64 {
        self.hits
    }
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// 强制失效，下次取用时重算（统计计数保留）。
    pub fn invalidate(&mut self) {
        self.key = None;
        self.summary = None;
        self.by_dimension.clear();
    }

    fn ensure_fresh(&mut self, doc: &ProjectDoc) {
        let key = summary_content_hash(doc);
        if self.key == Some(key) && self.summary.is_some() {
            self.hits += 1;
            return;
        }
        self.misses += 1;
        self.key = Some(key);
        self.summary = Some(summarize_all(doc));
        self.by_dimension.clear();
    }

    /// 取完整汇总（楼层/专业/清单项三维度）：内容未变返回缓存引用。
    pub fn get_or_compute(&mut self, doc: &ProjectDoc) -> &ProjectSummary {
        self.ensure_fresh(doc);
        self.summary.as_ref().expect("ensure_fresh 后必有汇总")
    }

    /// 取某维度条目：常用三维度直接借用完整汇总，
    /// 复合维度（楼层+专业/楼层+清单项）按维度单独缓存。
    /// 内容未变返回缓存切片引用，虚拟化列表可直接按下标取行。
    pub fn summarize_cached(
        &mut self,
        doc: &ProjectDoc,
        dimension: SummaryDimension,
    ) -> &[SummaryEntry] {
        self.ensure_fresh(doc);
        match dimension {
            SummaryDimension::Floor => &self.summary.as_ref().unwrap().by_floor,
            SummaryDimension::Specialty => &self.summary.as_ref().unwrap().by_specialty,
            SummaryDimension::ListItem => &self.summary.as_ref().unwrap().by_list_item,
            composite => self
                .by_dimension
                .entry(composite)
                .or_insert_with(|| summarize(doc, composite)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CalcRow, MeasureKind, MeasurementRecord, SavedCadDrawing};

    fn sample_doc() -> ProjectDoc {
        let meas = MeasurementRecord {
            id: "D01_M001".into(),
            drawing_id: "D01".into(),
            layer: "WALL".into(),
            kind: MeasureKind::Length,
            raw_value: 42.0,
            unit: "m".into(),
            label: "墙长".into(),
        };
        let mut wall1 = CalcRow::item(
            2,
            Specialty::Civil,
            "",
            "砌体墙",
            "10*0.24",
            "1",
            "m³",
            "240砖墙",
        );
        wall1.floor = "一层".into();
        wall1.item_code = "010401001001".into();
        wall1.item_feature = "240厚页岩砖".into();
        // 二层同清单项：行 floor 空，靠来源量测->图纸楼层（二层）归属
        let mut wall2 = CalcRow::item_from_measurement(
            2,
            Specialty::Civil,
            "砌体墙",
            "D01_M001*0.1",
            "m³",
            "240砖墙",
            &meas,
        );
        wall2.item_code = "010401001001".into();
        wall2.item_feature = "240厚页岩砖".into();
        let mut floor_row = CalcRow::item(
            2,
            Specialty::Decoration,
            "",
            "客厅地面",
            "22.68",
            "1",
            "m²",
            "",
        );
        floor_row.floor = "一层".into();
        let bad = CalcRow::item(
            2,
            Specialty::Civil,
            "",
            "坏行",
            "不存在变量*2",
            "1",
            "m³",
            "",
        );
        ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "土建"),
                wall1,
                wall2,
                floor_row,
                bad,
            ],
            drawings: vec![SavedCadDrawing {
                id: "D01".into(),
                name: "二层平面".into(),
                floor: "二层".into(),
                ..Default::default()
            }],
            measurements: vec![meas],
            ..Default::default()
        }
    }

    #[test]
    fn summarize_by_floor_specialty_list_item() {
        let doc = sample_doc();
        // 按楼层： 一层 m³ 2.4 / 一层 m² 22.68 / 二层 m³ 4.2 / 未分楼层 m³(坏行 error)
        let by_floor = summarize_by_floor(&doc);
        let find = |floor: &str, unit: &str| {
            by_floor
                .iter()
                .find(|e| e.floor == floor && e.unit == unit)
                .unwrap()
        };
        assert!((find("一层", "m³").quantity - 2.4).abs() < 1e-9);
        assert!((find("一层", "m²").quantity - 22.68).abs() < 1e-9);
        assert!(
            (find("二层", "m³").quantity - 4.2).abs() < 1e-9,
            "图纸楼层回退"
        );
        assert_eq!(find(UNASSIGNED_FLOOR, "m³").error_row_count, 1);
        assert_eq!(
            by_floor.last().unwrap().floor,
            UNASSIGNED_FLOOR,
            "未分楼层排最后"
        );

        // 按专业：土建 m³ = 2.4+4.2，装修 m²
        let by_spec = summarize_by_specialty(&doc);
        let civil = by_spec
            .iter()
            .find(|e| e.specialty == Some(Specialty::Civil))
            .unwrap();
        assert!((civil.quantity - 6.6).abs() < 1e-9);
        assert_eq!(civil.row_count, 2);
        assert_eq!(civil.error_row_count, 1);

        // 按清单项：同编码/名称/特征/单位跨楼层合并
        let by_item = summarize_by_list_item(&doc);
        let wall = by_item
            .iter()
            .find(|e| e.item_code == "010401001001")
            .unwrap();
        assert_eq!(wall.item_name, "砌体墙");
        assert_eq!(wall.item_feature, "240厚页岩砖");
        assert!((wall.quantity - 6.6).abs() < 1e-9);
        assert_eq!(wall.row_indices, vec![1, 2]);
        assert_eq!(wall.key_label(), "010401001001 砌体墙");

        let all = summarize_all(&doc);
        assert_eq!(all.item_row_count, 4);
        assert_eq!(all.error_row_count, 1);
        // 楼层+专业复合维度
        let fs = summarize(&doc, SummaryDimension::FloorSpecialty);
        assert!(
            fs.iter()
                .any(|e| e.floor == "二层" && e.specialty == Some(Specialty::Civil))
        );
    }

    #[test]
    fn summary_cache_hit_invalidate_and_cosmetic_change() {
        let mut doc = sample_doc();
        let mut cache = SummaryCache::new();
        assert_eq!(cache.cached_key(), None);
        assert!(!cache.is_fresh(&doc));

        let first = cache.get_or_compute(&doc).clone();
        assert_eq!(first, summarize_all(&doc));
        assert_eq!((cache.hits(), cache.misses()), (0, 1));
        assert!(cache.is_fresh(&doc));
        assert_eq!(cache.cached_key(), Some(summary_content_hash(&doc)));

        // 内容未变：命中复用（虚拟化每帧取用零重算）
        assert_eq!(cache.get_or_compute(&doc), &first);
        assert_eq!(
            cache.summarize_cached(&doc, SummaryDimension::Floor),
            first.by_floor.as_slice()
        );
        // 复合维度单独缓存且与直接计算一致
        let composite = cache
            .summarize_cached(&doc, SummaryDimension::FloorListItem)
            .to_vec();
        assert_eq!(composite, summarize(&doc, SummaryDimension::FloorListItem));
        assert_eq!(cache.misses(), 1, "同内容不应重算");

        // 不影响汇总的改动（项目名/锁定/核对状态/覆盖原因）不失效
        doc.project_name = "改名".into();
        doc.rows[1].locked = true;
        doc.rows[1].review_status = crate::ReviewStatus::Verified;
        doc.rows[1].override_reason = "签证".into();
        assert!(cache.is_fresh(&doc), "无关改动不应使汇总缓存失效");
        assert_eq!(cache.get_or_compute(&doc), &first);
        assert_eq!(cache.misses(), 1);

        // 公式变化 → 失效重算，复合维度缓存一并刷新
        doc.rows[1].formula = "20*0.24".into();
        assert!(!cache.is_fresh(&doc));
        let second = cache.get_or_compute(&doc).clone();
        assert_eq!(cache.misses(), 2);
        assert_ne!(second, first);
        let civil = second
            .by_specialty
            .iter()
            .find(|e| e.specialty == Some(Specialty::Civil))
            .unwrap();
        assert!(
            (civil.quantity - 9.0).abs() < 1e-9,
            "4.8+4.2，{}",
            civil.quantity
        );
        assert_eq!(
            cache.summarize_cached(&doc, SummaryDimension::FloorListItem),
            summarize(&doc, SummaryDimension::FloorListItem).as_slice()
        );

        // 量测值/参数值变化同样失效
        let mut doc2 = doc.clone();
        doc2.measurements[0].raw_value = 50.0;
        assert!(!cache.is_fresh(&doc2));
        let mut doc3 = doc.clone();
        doc3.parameters[0].value += 1.0;
        assert!(!cache.is_fresh(&doc3));

        // 手动失效后重算，统计保留
        cache.invalidate();
        assert_eq!(cache.cached_key(), None);
        assert_eq!(cache.get_or_compute(&doc), &second);
        assert_eq!(cache.misses(), 3);
    }

    #[test]
    fn summary_detail_children_excluded_summary_row_counted_once() {
        // beta.31 C1：逐间子行（带汇总子行标记）不聚合，
        // 汇总行引用子行求和只计一次
        let mut detail1 = CalcRow::item(
            3,
            Specialty::Decoration,
            "D01房1地面",
            "客厅地面",
            "24",
            "1",
            "m²",
            "[汇总子行]逐间明细",
        );
        detail1.floor = "一层".into();
        let mut detail2 = CalcRow::item(
            3,
            Specialty::Decoration,
            "D01房2地面",
            "卧室地面",
            "15",
            "1",
            "m²",
            "[汇总子行]逐间明细",
        );
        detail2.floor = "一层".into();
        let mut summary = CalcRow::item(
            3,
            Specialty::Decoration,
            "D01地面汇总",
            "地面汇总",
            "D01房1地面[客厅地面]+D01房2地面[卧室地面]",
            "1",
            "m²",
            "汇总行是结算行",
        );
        summary.floor = "一层".into();
        let doc = ProjectDoc {
            rows: vec![
                CalcRow::group(1, Specialty::Decoration, "房间装修"),
                CalcRow::group(2, Specialty::Decoration, "地面工程"),
                detail1,
                detail2,
                summary,
            ],
            ..Default::default()
        };
        let by_item = summarize_by_list_item(&doc);
        assert_eq!(by_item.len(), 1, "清单只含汇总行：{by_item:?}");
        assert_eq!(by_item[0].item_name, "地面汇总");
        assert!((by_item[0].quantity - 39.0).abs() < 1e-9, "不双计为 78");
        let by_floor = summarize_by_floor(&doc);
        assert_eq!(by_floor.len(), 1);
        assert!((by_floor[0].quantity - 39.0).abs() < 1e-9);
        // 分组小计同样只含汇总行
        let evals = evaluate_tree(&doc);
        assert!((evals[1].group_totals["m²"] - 39.0).abs() < 1e-9);
        assert!((evals[0].group_totals["m²"] - 39.0).abs() < 1e-9);
    }

    #[test]
    fn exclude_from_total_not_summarized_and_restores() {
        // beta.7 对账：不计行不进楼层/专业/清单任一维度汇总，
        // 待指认警告也不含它；取消后恢复；内容哈希随标志变化
        // （汇总缓存失效）
        let mut counted = CalcRow::item(1, Specialty::Civil, "", "砌体墙", "6", "1", "m³", "");
        counted.floor = "一层".into();
        counted.location = "一层".into();
        let mut excluded =
            CalcRow::item(1, Specialty::Civil, "", "材质待核对墙", "10", "1", "m³", "");
        excluded.floor = "一层".into();
        excluded.location = "A区".into();
        excluded.exclude_from_total = true;
        let mut doc = ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "土建"),
                counted,
                excluded,
            ],
            ..Default::default()
        };
        for dim in [
            SummaryDimension::Floor,
            SummaryDimension::Specialty,
            SummaryDimension::ListItem,
            SummaryDimension::FloorSpecialty,
            SummaryDimension::FloorListItem,
        ] {
            let entries = summarize(&doc, dim);
            let total: f64 = entries.iter().map(|e| e.quantity).sum();
            assert!(
                (total - 6.0).abs() < 1e-9,
                "{dim:?} 只含计入行 6：{entries:?}"
            );
            assert!(
                entries.iter().all(|e| !e.row_indices.contains(&2)),
                "{dim:?} 不计行下标不得入聚合"
            );
        }
        assert_eq!(
            unassigned_material_totals(&doc).row_count,
            0,
            "不计的待指认量未进合计，警告不得含它"
        );
        let hash_excluded = summary_content_hash(&doc);
        // 取消不计 → 汇总与待指认警告恢复，哈希变化使缓存失效
        doc.rows[2].exclude_from_total = false;
        assert_ne!(summary_content_hash(&doc), hash_excluded);
        let by_item = summarize_by_list_item(&doc);
        let total: f64 = by_item.iter().map(|e| e.quantity).sum();
        assert!((total - 16.0).abs() < 1e-9, "取消后恢复 6+10：{by_item:?}");
        assert_eq!(unassigned_material_totals(&doc).row_count, 1);
        assert!((unassigned_material_totals(&doc).volume_m3 - 10.0).abs() < 1e-9);
    }

    #[test]
    fn summary_content_hash_is_deterministic() {
        let doc = sample_doc();
        assert_eq!(
            summary_content_hash(&doc),
            summary_content_hash(&doc.clone())
        );
        let mut other = doc.clone();
        other.rows[1].floor = "三层".into();
        assert_ne!(summary_content_hash(&doc), summary_content_hash(&other));
    }
}
