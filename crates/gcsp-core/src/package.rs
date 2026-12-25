//! 协作工程包：把一个工程（计算行 + 量测/图纸/映射/模板/参数）打包导出，
//! 另一方导入时与本地工程合并。合并为纯函数：先按行 id
//! （`var_name`，其次来源量测 id）比对、再按名称比对；同名/同 id 但
//! 公式或单位不同记为冲突，由合并策略决定保留本地 / 采用导入 /
//! 两者保留（导入行改名）。新行直接追加，量测等附属数据按 id 补齐，
//! 保证导入行公式引用的量测/参数随包到达、不悬空。

use crate::{CalcRow, ProjectDoc, RowKind};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// 工程包格式标识（导入时校验，防把普通 .gcsp/其它 JSON 当包合并）。
pub const PACKAGE_KIND: &str = "songshu-qto-project-package";
/// 工程包格式版本（结构变更时递增；导入拒绝更高版本）。
pub const PACKAGE_FORMAT_VERSION: u32 = 1;

fn default_package_kind() -> String {
    PACKAGE_KIND.into()
}
fn default_format_version() -> u32 {
    PACKAGE_FORMAT_VERSION
}

/// 工程包：格式头 + 完整工程快照。导出时间由界面填（core 不取时钟）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectPackage {
    #[serde(default = "default_package_kind")]
    pub kind: String,
    #[serde(default = "default_format_version")]
    pub format_version: u32,
    #[serde(default)]
    pub exported_at: String,
    /// 导出方工程名（与 doc.project_name 一致，列表展示免解包）
    #[serde(default)]
    pub project_name: String,
    #[serde(default)]
    pub doc: ProjectDoc,
}

impl Default for ProjectPackage {
    fn default() -> Self {
        Self {
            kind: default_package_kind(),
            format_version: PACKAGE_FORMAT_VERSION,
            exported_at: String::new(),
            project_name: String::new(),
            doc: ProjectDoc::default(),
        }
    }
}

/// 导出工程包（克隆快照，不改本地工程）。
pub fn export_package(doc: &ProjectDoc, exported_at: impl Into<String>) -> ProjectPackage {
    ProjectPackage {
        kind: PACKAGE_KIND.into(),
        format_version: PACKAGE_FORMAT_VERSION,
        exported_at: exported_at.into(),
        project_name: doc.project_name.clone(),
        doc: doc.clone(),
    }
}

impl ProjectPackage {
    pub fn to_json_string(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| format!("工程包序列化失败: {e}"))
    }

    /// 解析工程包 JSON 并校验格式头/版本。
    pub fn from_json_str(txt: &str) -> Result<Self, String> {
        let pkg: ProjectPackage =
            serde_json::from_str(txt).map_err(|e| format!("无法识别的工程包格式: {e}"))?;
        pkg.validate()?;
        Ok(pkg)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.kind.trim() != PACKAGE_KIND {
            return Err(format!(
                "不是松鼠算量工程包（kind={}），拒绝导入合并",
                self.kind
            ));
        }
        if self.format_version > PACKAGE_FORMAT_VERSION {
            return Err(format!(
                "工程包格式版本 {} 高于本机支持的 {}，请先升级软件",
                self.format_version, PACKAGE_FORMAT_VERSION
            ));
        }
        Ok(())
    }
}

/// 合并策略（冲突行如何处理；无冲突新行一律追加）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum MergeStrategy {
    /// 保留本地：冲突行不改动（默认，最安全）
    #[default]
    KeepLocal,
    /// 采用导入：冲突行以导入行整体替换本地行
    UseImported,
    /// 两者保留：导入行改名（「名称（导入）」）后追加，
    /// 引用代码同步改名防变量重复
    KeepBothRenamed,
}

impl MergeStrategy {
    pub fn label(&self) -> &'static str {
        match self {
            Self::KeepLocal => "保留本地",
            Self::UseImported => "采用导入",
            Self::KeepBothRenamed => "两者保留（导入改名）",
        }
    }
}

/// 冲突类别：同 id/同名行公式和/或单位不同。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum PackageConflictKind {
    FormulaDiffers,
    UnitDiffers,
    FormulaAndUnitDiffers,
}

impl PackageConflictKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::FormulaDiffers => "公式不同",
            Self::UnitDiffers => "单位不同",
            Self::FormulaAndUnitDiffers => "公式与单位都不同",
        }
    }
}

/// 一条行冲突（导入前预览与合并后报告共用）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PackageConflict {
    pub kind: PackageConflictKind,
    /// 比对键：行 id（var_name/来源量测 id）或名称
    pub key: String,
    /// 按 id 匹配（true）还是按名称匹配（false）
    pub matched_by_id: bool,
    pub local_index: usize,
    pub imported_index: usize,
    pub local_name: String,
    pub imported_name: String,
    pub local_formula: String,
    pub imported_formula: String,
    pub local_unit: String,
    pub imported_unit: String,
}

/// 行的比对 id：引用代码 var_name 优先，其次来源量测 id；都无为 None
/// （只能按名称比对）。
pub fn package_row_id(row: &CalcRow) -> Option<String> {
    let var = row.var_name.trim();
    if !var.is_empty() {
        return Some(var.to_string());
    }
    row.source_measurement_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

struct RowMatch {
    local_index: usize,
    imported_index: usize,
    key: String,
    matched_by_id: bool,
}

/// 行配对：先 id 精确配对（每行至多配一次），剩余再按名称配对。
fn match_rows(local: &[CalcRow], imported: &[CalcRow]) -> (Vec<RowMatch>, Vec<usize>) {
    let mut used_local: HashSet<usize> = HashSet::new();
    let mut matched_imported: HashSet<usize> = HashSet::new();
    let mut matches = Vec::new();

    for (ii, irow) in imported.iter().enumerate() {
        let Some(id) = package_row_id(irow) else {
            continue;
        };
        if let Some(li) = local.iter().enumerate().position(|(li, lrow)| {
            !used_local.contains(&li) && package_row_id(lrow).as_deref() == Some(id.as_str())
        }) {
            used_local.insert(li);
            matched_imported.insert(ii);
            matches.push(RowMatch {
                local_index: li,
                imported_index: ii,
                key: id,
                matched_by_id: true,
            });
        }
    }
    for (ii, irow) in imported.iter().enumerate() {
        if matched_imported.contains(&ii) {
            continue;
        }
        let name = irow.name.trim();
        if name.is_empty() {
            continue;
        }
        if let Some(li) = local
            .iter()
            .enumerate()
            .position(|(li, lrow)| !used_local.contains(&li) && lrow.name.trim() == name)
        {
            used_local.insert(li);
            matched_imported.insert(ii);
            matches.push(RowMatch {
                local_index: li,
                imported_index: ii,
                key: name.to_string(),
                matched_by_id: false,
            });
        }
    }
    let unmatched: Vec<usize> = (0..imported.len())
        .filter(|ii| !matched_imported.contains(ii))
        .collect();
    (matches, unmatched)
}

fn conflict_of(local: &CalcRow, imported: &CalcRow, m: &RowMatch) -> Option<PackageConflict> {
    // 分组行无公式/单位，同名即视为同一分组，不报冲突
    if local.kind == RowKind::Group && imported.kind == RowKind::Group {
        return None;
    }
    let formula_diff = local.formula.trim() != imported.formula.trim();
    let unit_diff = local.unit.trim() != imported.unit.trim();
    if !formula_diff && !unit_diff {
        return None;
    }
    Some(PackageConflict {
        kind: match (formula_diff, unit_diff) {
            (true, true) => PackageConflictKind::FormulaAndUnitDiffers,
            (true, false) => PackageConflictKind::FormulaDiffers,
            _ => PackageConflictKind::UnitDiffers,
        },
        key: m.key.clone(),
        matched_by_id: m.matched_by_id,
        local_index: m.local_index,
        imported_index: m.imported_index,
        local_name: local.name.clone(),
        imported_name: imported.name.clone(),
        local_formula: local.formula.clone(),
        imported_formula: imported.formula.clone(),
        local_unit: local.unit.clone(),
        imported_unit: imported.unit.clone(),
    })
}

/// 导入前冲突预览：只比对不合并（同 id/同名不同公式/单位的行）。
pub fn package_conflicts(local: &ProjectDoc, package: &ProjectPackage) -> Vec<PackageConflict> {
    let (matches, _) = match_rows(&local.rows, &package.doc.rows);
    matches
        .iter()
        .filter_map(|m| {
            conflict_of(
                &local.rows[m.local_index],
                &package.doc.rows[m.imported_index],
                m,
            )
        })
        .collect()
}

/// 合并结果报告（合并后的工程 + 冲突与各类计数，供界面展示/审计）。
#[derive(Debug, Clone, PartialEq)]
pub struct PackageMergeOutcome {
    pub doc: ProjectDoc,
    pub strategy: MergeStrategy,
    pub conflicts: Vec<PackageConflict>,
    /// 追加的新行数（含两者保留时改名追加的冲突行）
    pub added_rows: usize,
    /// 采用导入替换的冲突行数
    pub updated_rows: usize,
    /// 保留本地未改动的冲突行数
    pub kept_local_rows: usize,
    /// 两者保留时改名追加的行名（新名称列表）
    pub renamed_rows: Vec<String>,
    /// 公式/单位一致、跳过的配对行数
    pub unchanged_rows: usize,
    /// 补齐的量测/图纸/映射/模板/参数数
    pub added_measurements: usize,
    pub added_drawings: usize,
    pub added_mappings: usize,
    pub added_templates: usize,
    pub added_parameters: usize,
    /// 同 id 但数值/单位不同的量测 id（按策略保留本地或采用导入）
    pub measurement_conflicts: Vec<String>,
    /// 同名但值不同的参数名（同上）
    pub parameter_conflicts: Vec<String>,
}

fn unique_name(base: &str, taken: &HashSet<String>) -> String {
    let first = format!("{base}（导入）");
    if !taken.contains(&first) {
        return first;
    }
    for n in 2.. {
        let cand = format!("{base}（导入{n}）");
        if !taken.contains(&cand) {
            return cand;
        }
    }
    unreachable!()
}

/// 导入合并（纯函数，不改入参）：按策略处理冲突行，追加新行，
/// 并补齐量测/图纸/映射/自定义模板/工程参数/差异记录。
/// 附属数据同 id 不同内容时：KeepLocal/KeepBothRenamed 保留本地，
/// UseImported 采用导入；冲突 id/名记入报告。
pub fn merge_package(
    local: &ProjectDoc,
    package: &ProjectPackage,
    strategy: MergeStrategy,
) -> Result<PackageMergeOutcome, String> {
    package.validate()?;
    let imported = &package.doc;
    let mut doc = local.clone();
    let (matches, unmatched) = match_rows(&local.rows, &imported.rows);

    let mut conflicts = Vec::new();
    let (mut updated, mut kept, mut unchanged) = (0usize, 0usize, 0usize);
    let mut renamed_rows: Vec<String> = Vec::new();
    let mut appended: Vec<CalcRow> = Vec::new();

    for m in &matches {
        let lrow = &local.rows[m.local_index];
        let irow = &imported.rows[m.imported_index];
        match conflict_of(lrow, irow, m) {
            None => unchanged += 1,
            Some(conflict) => {
                conflicts.push(conflict);
                match strategy {
                    MergeStrategy::KeepLocal => kept += 1,
                    MergeStrategy::UseImported => {
                        doc.rows[m.local_index] = irow.clone();
                        updated += 1;
                    }
                    MergeStrategy::KeepBothRenamed => {
                        let mut taken: HashSet<String> =
                            doc.rows.iter().map(|r| r.name.trim().to_string()).collect();
                        taken.extend(appended.iter().map(|r| r.name.trim().to_string()));
                        let mut row = irow.clone();
                        row.name = unique_name(irow.name.trim(), &taken);
                        // 引用代码同步改名，避免变量重复定义覆盖本地行
                        let var = row.var_name.trim().to_string();
                        if !var.is_empty() {
                            let taken_vars: HashSet<String> = doc
                                .rows
                                .iter()
                                .chain(appended.iter())
                                .map(|r| r.var_name.trim().to_string())
                                .collect();
                            let mut cand = format!("{var}_导入");
                            let mut n = 2;
                            while taken_vars.contains(&cand) {
                                cand = format!("{var}_导入{n}");
                                n += 1;
                            }
                            row.var_name = cand;
                        }
                        renamed_rows.push(row.name.clone());
                        appended.push(row);
                    }
                }
            }
        }
    }
    for ii in &unmatched {
        appended.push(imported.rows[*ii].clone());
    }
    let added_rows = appended.len();
    doc.rows.extend(appended);

    // ---- 附属数据补齐（导入行引用的量测/参数不悬空）----
    let mut measurement_conflicts = Vec::new();
    let mut added_measurements = 0usize;
    for m in &imported.measurements {
        match doc.measurements.iter_mut().find(|x| x.id == m.id) {
            None => {
                doc.measurements.push(m.clone());
                added_measurements += 1;
            }
            Some(existing) => {
                if existing.raw_value != m.raw_value || existing.unit != m.unit {
                    measurement_conflicts.push(m.id.clone());
                    if strategy == MergeStrategy::UseImported {
                        *existing = m.clone();
                    }
                }
            }
        }
    }

    let mut parameter_conflicts = Vec::new();
    let mut added_parameters = 0usize;
    for p in &imported.parameters {
        match doc
            .parameters
            .iter_mut()
            .find(|x| x.name.trim() == p.name.trim())
        {
            None => {
                doc.parameters.push(p.clone());
                added_parameters += 1;
            }
            Some(existing) => {
                if existing.value != p.value {
                    parameter_conflicts.push(p.name.clone());
                    if strategy == MergeStrategy::UseImported {
                        *existing = p.clone();
                    }
                }
            }
        }
    }

    let mut added_drawings = 0usize;
    for d in &imported.drawings {
        if !doc.drawings.iter().any(|x| x.id == d.id) {
            doc.drawings.push(d.clone());
            added_drawings += 1;
        }
    }

    let mapping_key = |m: &crate::MappingRule| {
        if !m.id.trim().is_empty() {
            format!("id:{}", m.id.trim())
        } else {
            format!(
                "{}|{}|{}|{}",
                m.layer_pattern, m.block_pattern, m.category, m.item_name
            )
        }
    };
    let mut added_mappings = 0usize;
    for m in &imported.mappings {
        if !doc
            .mappings
            .iter()
            .any(|x| mapping_key(x) == mapping_key(m))
        {
            doc.mappings.push(m.clone());
            added_mappings += 1;
        }
    }

    let mut added_templates = 0usize;
    for t in &imported.custom_templates {
        let exists = doc.custom_templates.iter().any(|x| {
            (!t.id.trim().is_empty() && x.id.trim() == t.id.trim())
                || x.name.trim() == t.name.trim()
        });
        if !exists {
            doc.custom_templates.push(t.clone());
            added_templates += 1;
        }
    }

    for rec in &imported.diff_records {
        if !doc.diff_records.contains(rec) {
            doc.diff_records.push(rec.clone());
        }
    }

    Ok(PackageMergeOutcome {
        doc,
        strategy,
        conflicts,
        added_rows,
        updated_rows: updated,
        kept_local_rows: kept,
        renamed_rows,
        unchanged_rows: unchanged,
        added_measurements,
        added_drawings,
        added_mappings,
        added_templates,
        added_parameters,
        measurement_conflicts,
        parameter_conflicts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MeasureKind, MeasurementRecord, Specialty};

    fn item(var: &str, name: &str, formula: &str, unit: &str) -> CalcRow {
        CalcRow::item(1, Specialty::Civil, var, name, formula, "1", unit, "")
    }

    fn local_doc() -> ProjectDoc {
        ProjectDoc {
            project_name: "本地工程".into(),
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "土建"),
                item("V墙", "砌体墙", "42*层高*墙厚", "m³"),
                item("", "门 900×2100", "3[樘数]", "樘"),
                item("", "客厅地面", "22.68", "m²"),
            ],
            measurements: vec![MeasurementRecord {
                id: "D01_M001".into(),
                drawing_id: "D01".into(),
                layer: "WALL".into(),
                kind: MeasureKind::Length,
                raw_value: 42.0,
                unit: "m".into(),
                label: "墙长".into(),
            }],
            parameters: crate::default_parameters(),
            ..Default::default()
        }
    }

    fn imported_doc() -> ProjectDoc {
        let mut doc = local_doc();
        doc.project_name = "协作方工程".into();
        doc.rows = vec![
            CalcRow::group(0, Specialty::Civil, "土建"), // 同名分组：无冲突
            item("V墙", "砌体墙", "40*层高*墙厚", "m³"), // 同 id 公式不同
            item("", "门 900×2100", "5[樘数]", "樘"),    // 同名公式不同
            item("", "客厅地面", "22.68", "m³"),         // 同名单位不同（m²→m³）
            item("", "窗 1500×1500", "4[樘数]", "樘"),   // 新行
        ];
        doc.measurements[0].raw_value = 40.0; // 同 id 量测值不同
        doc.measurements.push(MeasurementRecord {
            id: "D01_M002".into(),
            drawing_id: "D01".into(),
            layer: "WINDOW".into(),
            kind: MeasureKind::Count,
            raw_value: 4.0,
            unit: "樘".into(),
            label: "窗个数".into(),
        });
        doc.set_parameter("层高", 3.3).unwrap();
        doc
    }

    #[test]
    fn export_import_roundtrip_and_validation() {
        let pkg = export_package(&local_doc(), "2026-12-25T23:00:00+08:00");
        assert_eq!(pkg.kind, PACKAGE_KIND);
        assert_eq!(pkg.project_name, "本地工程");
        let back = ProjectPackage::from_json_str(&pkg.to_json_string().unwrap()).unwrap();
        assert_eq!(back, pkg);
        // 非工程包 / 版本过高拒绝
        assert!(ProjectPackage::from_json_str(r#"{"kind":"other","doc":{}}"#).is_err());
        let mut future = pkg.clone();
        future.format_version = PACKAGE_FORMAT_VERSION + 1;
        assert!(future.validate().is_err());
        assert!(merge_package(&local_doc(), &future, MergeStrategy::KeepLocal).is_err());
    }

    #[test]
    fn conflicts_preview_by_id_and_name() {
        let pkg = export_package(&imported_doc(), "");
        let conflicts = package_conflicts(&local_doc(), &pkg);
        assert_eq!(conflicts.len(), 3, "{conflicts:?}");
        let wall = &conflicts[0];
        assert!(wall.matched_by_id && wall.key == "V墙");
        assert_eq!(wall.kind, PackageConflictKind::FormulaDiffers);
        let door = conflicts.iter().find(|c| c.key == "门 900×2100").unwrap();
        assert!(!door.matched_by_id);
        assert_eq!(door.local_unit, "樘");
        let ground = conflicts.iter().find(|c| c.key == "客厅地面").unwrap();
        assert_eq!(ground.kind, PackageConflictKind::UnitDiffers);
        assert_eq!(ground.local_unit, "m²");
        assert_eq!(ground.imported_unit, "m³");
    }

    #[test]
    fn merge_keep_local_appends_new_and_aux() {
        let local = local_doc();
        let pkg = export_package(&imported_doc(), "");
        let out = merge_package(&local, &pkg, MergeStrategy::KeepLocal).unwrap();
        assert_eq!(out.conflicts.len(), 3);
        assert_eq!(out.kept_local_rows, 3);
        assert_eq!(out.updated_rows, 0);
        assert_eq!(out.added_rows, 1, "只有窗行是新行");
        assert_eq!(out.unchanged_rows, 1, "同名分组");
        // 本地行未被改动，入参未被修改（纯函数）
        assert_eq!(out.doc.rows[1].formula, "42*层高*墙厚");
        assert_eq!(local.rows.len(), 4);
        assert!(
            out.doc
                .rows
                .iter()
                .any(|r| r.name == "窗 1500×1500" && r.unit == "樘")
        );
        // 附属：新量测补齐、同 id 量测冲突保留本地并报告、参数同理
        assert_eq!(out.added_measurements, 1);
        assert_eq!(out.measurement_conflicts, vec!["D01_M001"]);
        assert_eq!(
            out.doc
                .measurements
                .iter()
                .find(|m| m.id == "D01_M001")
                .unwrap()
                .raw_value,
            42.0
        );
        assert_eq!(out.parameter_conflicts, vec!["层高"]);
        assert_eq!(out.doc.parameter_value("层高"), Some(3.0));
    }

    #[test]
    fn merge_use_imported_replaces_conflicts() {
        let pkg = export_package(&imported_doc(), "");
        let out = merge_package(&local_doc(), &pkg, MergeStrategy::UseImported).unwrap();
        assert_eq!(out.updated_rows, 3);
        assert_eq!(out.kept_local_rows, 0);
        assert_eq!(out.doc.rows[1].formula, "40*层高*墙厚");
        assert_eq!(out.doc.rows[2].formula, "5[樘数]");
        assert_eq!(out.doc.rows[3].unit, "m³");
        assert_eq!(
            out.doc
                .measurements
                .iter()
                .find(|m| m.id == "D01_M001")
                .unwrap()
                .raw_value,
            40.0,
            "量测冲突采用导入"
        );
        assert_eq!(out.doc.parameter_value("层高"), Some(3.3));
    }

    #[test]
    fn merge_keep_both_renames_imported() {
        let pkg = export_package(&imported_doc(), "");
        let out = merge_package(&local_doc(), &pkg, MergeStrategy::KeepBothRenamed).unwrap();
        assert_eq!(out.added_rows, 4, "3 条冲突改名追加 + 1 条新行");
        assert_eq!(
            out.renamed_rows,
            vec!["砌体墙（导入）", "门 900×2100（导入）", "客厅地面（导入）"]
        );
        // 本地行保留，导入行改名且引用代码同步改名防重复
        assert!(
            out.doc
                .rows
                .iter()
                .any(|r| r.name == "砌体墙" && r.var_name == "V墙")
        );
        let renamed = out
            .doc
            .rows
            .iter()
            .find(|r| r.name == "砌体墙（导入）")
            .unwrap();
        assert_eq!(renamed.var_name, "V墙_导入");
        assert_eq!(renamed.formula, "40*层高*墙厚");
        // 再次合并同一包：改名行已存在则再加序号，不重名
        let out2 = merge_package(&out.doc, &pkg, MergeStrategy::KeepBothRenamed).unwrap();
        assert!(out2.renamed_rows.iter().any(|n| n == "砌体墙（导入2）"));
        let names: HashSet<&str> = out2.doc.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names.len(), out2.doc.rows.len(), "行名无重复");
    }
}
