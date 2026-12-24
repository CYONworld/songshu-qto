use crate::{CalcRow, ProjectDoc, ReviewStatus, Specialty};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 内置向导模板元数据版本（scope/assumptions 变更时递增）。
pub const BUILTIN_TEMPLATE_VERSION: &str = "1.0";

fn default_template_version() -> String { BUILTIN_TEMPLATE_VERSION.into() }

/// 模板元数据：适用范围 / 前提假设 / 版本，供 UI 展示与审计。
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateMeta {
    pub title: String,
    pub desc: String,
    /// 适用范围，如 "矩形基坑、四面放坡"
    pub scope: String,
    /// 前提假设，如 "不含垫层外扩、地下水处理"
    pub assumptions: Vec<String>,
    pub version: String,
    pub specialty: Specialty,
}

/// 自定义模板的一个参数：公式中以 `{name}` 占位（也兼容 `{label}`）。
/// 全部字段可编辑并持久化到 .gcsp；旧工程 `fields:[{label,default_value,unit}]`
/// 经 serde alias 读入本结构，此时 `name` 为空、由 `label` 充当参数名。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct TemplateParam {
    /// 参数名，公式占位 `{参数名}`；旧文件缺失时回退到 label
    #[serde(default)]
    pub name: String,
    /// 显示标签，如 "墙厚"
    #[serde(default)]
    pub label: String,
    /// 默认值（数值或公式片段，如 "0.24"）；空 = 渲染时回退 "0"
    #[serde(default)]
    pub default_value: String,
    /// 单位，如 "m" / "m²" / "樘"
    #[serde(default)]
    pub unit: String,
}

impl TemplateParam {
    pub fn new(
        name: impl Into<String>,
        label: impl Into<String>,
        default_value: impl Into<String>,
        unit: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            default_value: default_value.into(),
            unit: unit.into(),
        }
    }

    /// 实际参数名：name 非空用 name，否则用 label（兼容旧 fields）。
    pub fn effective_name(&self) -> &str {
        let n = self.name.trim();
        if n.is_empty() { self.label.trim() } else { n }
    }

    /// 实际显示标签：label 非空用 label，否则用参数名。
    pub fn effective_label(&self) -> &str {
        let l = self.label.trim();
        if l.is_empty() { self.effective_name() } else { l }
    }
}

/// 旧版自定义模板输入字段（仅保留类型兼容；新代码用 [`TemplateParam`]）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct TemplateField {
    pub label: String,
    #[serde(default)]
    pub default_value: String,
    #[serde(default)]
    pub unit: String,
}

impl From<TemplateField> for TemplateParam {
    fn from(f: TemplateField) -> Self {
        TemplateParam {
            name: f.label.clone(),
            label: f.label,
            default_value: f.default_value,
            unit: f.unit,
        }
    }
}

impl From<TemplateParam> for TemplateField {
    fn from(p: TemplateParam) -> Self {
        TemplateField {
            label: p.effective_label().to_string(),
            default_value: p.default_value,
            unit: p.unit,
        }
    }
}

/// 用户自定义公式模板（持久化到 ProjectDoc.custom_templates）。
/// formula_template 中用 `{参数名}`（params[].name，也兼容 label）占位，
/// 旧模板的 `{1}`..`{n}` 按 params 顺序占位仍可用。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct CustomTemplate {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub specialty: Specialty,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub assumptions: Vec<String>,
    #[serde(default = "default_template_version")]
    pub version: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub formula_template: String,
    /// 参数定义；旧工程字段名 `fields` 经 alias 读入（name 空、label 为参数名）
    #[serde(default, alias = "fields")]
    pub params: Vec<TemplateParam>,
    #[serde(default)]
    pub note: String,
}

/// 从公式自动提取 `{参数名}` 占位生成参数表：按首次出现顺序、去重；
/// 纯数字占位 `{1}` 为旧位置占位，不生成参数。新参数 label=参数名，
/// default_value/unit 为空待编辑（渲染时空默认值回退 "0"）。
pub fn parse_params_from_formula(formula: &str) -> Vec<TemplateParam> {
    let mut params: Vec<TemplateParam> = Vec::new();
    for name in crate::formula::extract_placeholders(formula) {
        if name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if params.iter().any(|p| p.effective_name() == name) {
            continue;
        }
        params.push(TemplateParam {
            name: name.clone(),
            label: name,
            default_value: String::new(),
            unit: String::new(),
        });
    }
    params
}

/// 按参数名渲染自定义模板公式。取值顺序：values[参数名] → values[label]
/// → 参数 default_value → "0"（空字符串视为未填）。公式中未在 params
/// 定义的 `{占位}` 先查 values，查不到替换为 "0"；`{1}`..`{n}` 按
/// params 顺序取值。`[注释]` 原样保留。
pub fn render_custom_template(tpl: &CustomTemplate, values: &HashMap<String, String>) -> String {
    let resolve = |p: &TemplateParam| -> String {
        for key in [p.effective_name(), p.label.trim()] {
            if let Some(v) = values.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                return v.to_string();
            }
        }
        let d = p.default_value.trim();
        if d.is_empty() { "0".to_string() } else { d.to_string() }
    };
    crate::formula::replace_placeholders(&tpl.formula_template, |name| {
        if let Ok(n) = name.parse::<usize>() {
            if n >= 1 {
                if let Some(p) = tpl.params.get(n - 1) {
                    return Some(resolve(p));
                }
            }
        }
        if let Some(p) = tpl
            .params
            .iter()
            .find(|p| p.effective_name() == name || p.label.trim() == name)
        {
            return Some(resolve(p));
        }
        Some(
            values
                .get(name)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("0")
                .to_string(),
        )
    })
}

impl CustomTemplate {
    pub fn metadata(&self) -> TemplateMeta {
        TemplateMeta {
            title: self.name.clone(),
            desc: self.note.clone(),
            scope: self.scope.clone(),
            assumptions: self.assumptions.clone(),
            version: if self.version.trim().is_empty() { default_template_version() } else { self.version.clone() },
            specialty: self.specialty,
        }
    }

    /// 按 params 顺序用位置值渲染（兼容旧调用）；values 缺失/为空时
    /// 回退参数默认值，再缺失回退 "0"。
    pub fn render_formula(&self, values: &[String]) -> String {
        let map: HashMap<String, String> = self
            .params
            .iter()
            .zip(values.iter())
            .filter(|(_, v)| !v.trim().is_empty())
            .map(|(p, v)| (p.effective_name().to_string(), v.clone()))
            .collect();
        render_custom_template(self, &map)
    }

    /// 按参数名渲染，见 [`render_custom_template`]。
    pub fn render_with_values(&self, values: &HashMap<String, String>) -> String {
        render_custom_template(self, values)
    }

    /// 按公式中的 `{参数名}` 重建 params：顺序与公式一致，已有参数的
    /// label/default_value/unit 按参数名保留，新占位新建、已删占位移除。
    pub fn sync_params_from_formula(&mut self) {
        let parsed = parse_params_from_formula(&self.formula_template);
        self.params = parsed
            .into_iter()
            .map(|fresh| {
                match self.params.iter().find(|p| p.effective_name() == fresh.name) {
                    Some(old) => TemplateParam { name: fresh.name, ..old.clone() },
                    None => fresh,
                }
            })
            .collect();
    }

    /// 基本校验：名称/公式非空，参数名非空且不重复，默认值（若填）
    /// 可解析，占位符以 1 代入后公式语法可解析。
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("自定义模板名称不能为空".into());
        }
        if self.formula_template.trim().is_empty() {
            return Err("自定义模板公式不能为空".into());
        }
        let mut seen: Vec<&str> = Vec::new();
        for p in &self.params {
            let n = p.effective_name();
            if n.is_empty() {
                return Err("自定义模板参数名不能为空".into());
            }
            if seen.contains(&n) {
                return Err(format!("自定义模板参数名重复: {n}"));
            }
            seen.push(n);
            let d = p.default_value.trim();
            if !d.is_empty() {
                match crate::formula::parse_formula(d) {
                    Ok(Some(_)) => {}
                    _ => return Err(format!("参数「{n}」默认值不是有效数值/公式: {d}")),
                }
            }
        }
        let probe = self.render_formula(&vec!["1".to_string(); self.params.len()]);
        match crate::formula::parse_formula(&probe) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err("自定义模板公式为空".into()),
            Err(e) => Err(format!("自定义模板公式语法错误: {e}")),
        }
    }

    /// 按位置值生成计算行（状态：仅公式可推导）。
    pub fn build_rows(&self, level: u8, values: &[String]) -> Vec<CalcRow> {
        self.build_rows_with_formula(level, self.render_formula(values))
    }

    /// 按参数名值生成计算行（状态：仅公式可推导）。
    pub fn build_rows_with_values(
        &self,
        level: u8,
        values: &HashMap<String, String>,
    ) -> Vec<CalcRow> {
        self.build_rows_with_formula(level, render_custom_template(self, values))
    }

    fn build_rows_with_formula(&self, level: u8, formula: String) -> Vec<CalcRow> {
        let mut row = CalcRow::item(
            level,
            self.specialty,
            "",
            if self.name.trim().is_empty() { "自定义项目" } else { self.name.trim() },
            formula,
            "1",
            self.unit.clone(),
            if self.note.trim().is_empty() {
                format!("自定义模板 v{}", self.metadata().version)
            } else {
                self.note.clone()
            },
        );
        row.review_status = ReviewStatus::FormulaOnly;
        vec![row]
    }
}

pub const DIVISION_OPTIONS: [(&str, Specialty); 9] = [
    ("土方与基础", Specialty::Civil),
    ("主体结构", Specialty::Civil),
    ("砌体与屋面", Specialty::Civil),
    ("给排水保温", Specialty::Mep),
    ("强弱电配管", Specialty::Mep),
    ("暖通风管", Specialty::Mep),
    ("地面与踢脚", Specialty::Decoration),
    ("墙面与天棚", Specialty::Decoration),
    ("钢筋工程", Specialty::Rebar),
];

pub fn build_custom_project(name: String, selected: [bool; 9], expr_d: u8, total_d: u8) -> ProjectDoc {
    let clean_name = if name.trim().is_empty() { "未命名工程".into() } else { name.trim().to_string() };
    let mut rows = Vec::new();
    let any_civil = selected[0] || selected[1] || selected[2];
    let any_mep = selected[3] || selected[4] || selected[5];
    let any_deco = selected[6] || selected[7];

    if any_civil {
        rows.push(CalcRow::group(0, Specialty::Civil, "土建工程"));
        if selected[0] {
            rows.push(CalcRow::group(1, Specialty::Civil, "土方与基础"));
            rows.push(CalcRow::item(2, Specialty::Civil, "", "基坑挖土方", "0", "1", "m³", "土方"));
            rows.push(CalcRow::item(2, Specialty::Civil, "", "独立基础混凝土", "0", "1", "m³", "C30"));
        }
        if selected[1] {
            rows.push(CalcRow::group(1, Specialty::Civil, "主体结构"));
            rows.push(CalcRow::item(2, Specialty::Civil, "", "框架柱/梁/板混凝土", "0", "1", "m³", "C30"));
        }
        if selected[2] {
            rows.push(CalcRow::group(1, Specialty::Civil, "砌体与屋面"));
            rows.push(CalcRow::item(2, Specialty::Civil, "", "外墙/内墙砌筑", "0", "1", "m³", "扣门窗"));
        }
    }
    if any_mep {
        rows.push(CalcRow::group(0, Specialty::Mep, "水电安装工程"));
        if selected[3] {
            rows.push(CalcRow::group(1, Specialty::Mep, "给排水与保温"));
            rows.push(CalcRow::item(2, Specialty::Mep, "", "给水管道安装", "0", "1", "m", "PPR"));
            rows.push(CalcRow::item(2, Specialty::Mep, "", "管道绝热保温", "0", "1", "m³", "1.033系数"));
        }
        if selected[4] {
            rows.push(CalcRow::group(1, Specialty::Mep, "强弱电配管"));
            rows.push(CalcRow::item(2, Specialty::Mep, "", "电气配管配线", "0", "1", "m", "平面+立管"));
        }
        if selected[5] {
            rows.push(CalcRow::group(1, Specialty::Mep, "暖通风管"));
            rows.push(CalcRow::item(2, Specialty::Mep, "", "矩形风管展开面积", "0", "1", "m²", "镀锌钢板"));
        }
    }
    if any_deco {
        rows.push(CalcRow::group(0, Specialty::Decoration, "装饰装修工程"));
        if selected[6] {
            rows.push(CalcRow::group(1, Specialty::Decoration, "地面与踢脚"));
            rows.push(CalcRow::item(2, Specialty::Decoration, "S地", "地面铺贴面积", "0", "1", "m²", ""));
            rows.push(CalcRow::item(2, Specialty::Decoration, "", "踢脚线长度", "0", "1", "m", ""));
        }
        if selected[7] {
            rows.push(CalcRow::group(1, Specialty::Decoration, "墙面与天棚"));
            rows.push(CalcRow::item(2, Specialty::Decoration, "", "墙面抹灰/乳胶漆", "0", "1", "m²", "扣门窗"));
            rows.push(CalcRow::item(2, Specialty::Decoration, "", "天棚吊顶面积", "0", "1", "m²", ""));
        }
    }
    if selected[8] {
        rows.push(CalcRow::group(0, Specialty::Rebar, "钢筋工程"));
        rows.push(CalcRow::item(1, Specialty::Rebar, "", "梁/柱纵筋", "0", "1", "kg", "HRB400"));
        rows.push(CalcRow::item(1, Specialty::Rebar, "", "矩形箍筋", "0", "1", "kg", "135度弯钩"));
    }
    if rows.is_empty() {
        rows.push(CalcRow::group(0, Specialty::Civil, "分部工程一"));
        rows.push(CalcRow::item(1, Specialty::Civil, "", "新算量项目", "1.0*1.0", "1", "m³", ""));
    }
    ProjectDoc { schema_version: 2, project_name: clean_name, expr_decimals: expr_d, total_decimals: total_d, rows, drawings: Vec::new(), measurements: Vec::new(), mappings: Vec::new(), custom_templates: Vec::new(), parameters: crate::default_parameters() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardKind {
    PitEarthwork, PadFoundation, BrickWall, ConcreteSlab,
    PipeInsulation, RectDuctArea, ElecWire,
    RoomDecoration3, CeilingArea, StairFinish,
    RebarWeight, StirrupWeight,
}

impl WizardKind {
    pub fn for_specialty(spec: Specialty) -> Vec<WizardKind> {
        match spec {
            Specialty::Civil => vec![WizardKind::PitEarthwork, WizardKind::PadFoundation, WizardKind::BrickWall, WizardKind::ConcreteSlab],
            Specialty::Mep => vec![WizardKind::PipeInsulation, WizardKind::RectDuctArea, WizardKind::ElecWire],
            Specialty::Decoration => vec![WizardKind::RoomDecoration3, WizardKind::CeilingArea, WizardKind::StairFinish],
            Specialty::Rebar => vec![WizardKind::RebarWeight, WizardKind::StirrupWeight],
        }
    }

    pub fn title(&self) -> &'static str {
        match self {
            WizardKind::PitEarthwork => "放坡基坑土方",
            WizardKind::PadFoundation => "四棱台独基",
            WizardKind::BrickWall => "砌体墙扣门窗",
            WizardKind::ConcreteSlab => "现浇板/垫层",
            WizardKind::PipeInsulation => "管道绝热保温",
            WizardKind::RectDuctArea => "矩形风管面积",
            WizardKind::ElecWire => "电气配管配线",
            WizardKind::RoomDecoration3 => "房间装修三件",
            WizardKind::CeilingArea => "天棚吊顶面积",
            WizardKind::StairFinish => "台阶/踏步饰面",
            WizardKind::RebarWeight => "直筋长度重量",
            WizardKind::StirrupWeight => "矩形箍筋重量",
        }
    }

    pub fn desc(&self) -> &'static str {
        match self {
            WizardKind::PitEarthwork => "棱台公式自动算工作面与四面放坡土方",
            WizardKind::PadFoundation => "下阶长方体 + 上阶四棱台混凝土体积",
            WizardKind::BrickWall => "按墙总长×高扣除门窗后乘墙厚得体积",
            WizardKind::ConcreteSlab => "长×宽×厚×块数，可含损耗系数",
            WizardKind::PipeInsulation => "按规范 1.033 绝热系数算保温体积",
            WizardKind::RectDuctArea => "矩形风管周长×长度得展开面积",
            WizardKind::ElecWire => "平面管长+开关插座立管+预留再乘根数",
            WizardKind::RoomDecoration3 => "填一次长宽高，同时生成地面/踢脚/墙面",
            WizardKind::CeilingArea => "净面积减去柱子/井道并加灯槽展开",
            WizardKind::StairFinish => "踏面+踢面展开面积×梯段宽度",
            WizardKind::RebarWeight => "自动按 0.00617×d² 算理论重量(kg)",
            WizardKind::StirrupWeight => "按构件截面减保护层+弯钩算箍筋总重",
        }
    }

    pub fn all() -> [WizardKind; 12] {
        [
            WizardKind::PitEarthwork, WizardKind::PadFoundation, WizardKind::BrickWall,
            WizardKind::ConcreteSlab, WizardKind::PipeInsulation, WizardKind::RectDuctArea,
            WizardKind::ElecWire, WizardKind::RoomDecoration3, WizardKind::CeilingArea,
            WizardKind::StairFinish, WizardKind::RebarWeight, WizardKind::StirrupWeight,
        ]
    }

    pub fn specialty(&self) -> Specialty {
        match self {
            WizardKind::PitEarthwork | WizardKind::PadFoundation | WizardKind::BrickWall
            | WizardKind::ConcreteSlab => Specialty::Civil,
            WizardKind::PipeInsulation | WizardKind::RectDuctArea | WizardKind::ElecWire => Specialty::Mep,
            WizardKind::RoomDecoration3 | WizardKind::CeilingArea | WizardKind::StairFinish => Specialty::Decoration,
            WizardKind::RebarWeight | WizardKind::StirrupWeight => Specialty::Rebar,
        }
    }

    /// 适用范围（模板数据化元数据）
    pub fn scope(&self) -> &'static str {
        match self {
            WizardKind::PitEarthwork => "矩形基坑、四面同坡放坡的挖土方",
            WizardKind::PadFoundation => "下阶长方体 + 上阶四棱台的独立基础",
            WizardKind::BrickWall => "直墙段砌体，按面积扣门窗洞口",
            WizardKind::ConcreteSlab => "矩形现浇板/垫层",
            WizardKind::PipeInsulation => "直管段橡塑/岩棉绝热保温",
            WizardKind::RectDuctArea => "矩形截面风管展开面积",
            WizardKind::ElecWire => "配管穿线：平面 + 立管 + 预留",
            WizardKind::RoomDecoration3 => "矩形房间地面/踢脚/墙面一次生成",
            WizardKind::CeilingArea => "矩形房间天棚吊顶含灯槽展开",
            WizardKind::StairFinish => "直梯段踏步饰面展开",
            WizardKind::RebarWeight => "直筋按净长+锚固弯钩计重",
            WizardKind::StirrupWeight => "矩形箍筋按截面内净尺寸+弯钩计重",
        }
    }

    /// 前提假设（不含项/系数来源），审计时须知
    pub fn assumptions(&self) -> &'static [&'static str] {
        match self {
            WizardKind::PitEarthwork => &["四面放坡系数相同", "工作面四边相同", "不含地下水处理与支护"],
            WizardKind::PadFoundation => &["顶面为正方形（顶面宽=长）", "不含垫层与钢筋"],
            WizardKind::BrickWall => &["门窗按洞口面积全扣", "不含过梁、构造柱体积增减"],
            WizardKind::ConcreteSlab => &["按净长×净宽×厚，不扣柱头/洞口（除非改公式）"],
            WizardKind::PipeInsulation => &["绝热系数 1.033 按规范取定", "不含阀门法兰保温增量"],
            WizardKind::RectDuctArea => &["按外周长×长度，不含弯头三通增量（除非改附加系数）"],
            WizardKind::ElecWire => &["立管按处数×单处高估算", "预留长度为箱体半周长等经验值"],
            WizardKind::RoomDecoration3 => &["踢脚按周长减 0.9m 门洞、150mm 高估算", "墙面扣门窗洞口面积"],
            WizardKind::CeilingArea => &["灯槽按展开长×展开宽计", "扣洞/柱面积需人工填"],
            WizardKind::StairFinish => &["每级踏面+踢面展开相同", "不含休息平台"],
            WizardKind::RebarWeight => &["理论重量 0.00617×d² kg/m", "锚固弯钩长度人工填"],
            WizardKind::StirrupWeight => &["135°弯钩按 11.9d/个", "保护层四边相同"],
        }
    }

    pub fn version(&self) -> &'static str { BUILTIN_TEMPLATE_VERSION }

    pub fn metadata(&self) -> TemplateMeta {
        TemplateMeta {
            title: self.title().to_string(),
            desc: self.desc().to_string(),
            scope: self.scope().to_string(),
            assumptions: self.assumptions().iter().map(|s| s.to_string()).collect(),
            version: self.version().to_string(),
            specialty: self.specialty(),
        }
    }

    pub fn fields(&self) -> [(&'static str, &'static str); 5] {
        match self {
            WizardKind::PitEarthwork => [("垫层长 a(m)", "10.0"), ("垫层宽 b(m)", "8.0"), ("工作面 c(m)", "0.3"), ("挖深 H(m)", "2.0"), ("放坡系数 K", "0.5")],
            WizardKind::PadFoundation => [("底板长 A(m)", "2.4"), ("底板宽 B(m)", "2.4"), ("底阶高 h1(m)", "0.3"), ("顶面宽 a(m)", "0.8"), ("棱台高 h2(m)", "0.25")],
            WizardKind::BrickWall => [("墙中心总长 L(m)", "42.0"), ("墙高 H(m)", "3.0"), ("墙厚 d(m)", "0.24"), ("扣门面积(m²)", "3.15"), ("扣窗面积(m²)", "10.8")],
            WizardKind::ConcreteSlab => [("板净长 L(m)", "6.0"), ("板净宽 W(m)", "4.5"), ("板厚 h(m)", "0.12"), ("块数", "1"), ("损耗系数", "1.0")],
            WizardKind::PipeInsulation => [("管外径 D(m)", "0.108"), ("保温厚 δ(m)", "0.030"), ("水平管长(m)", "45.5"), ("立管根数", "2"), ("单根立管高(m)", "3.6")],
            WizardKind::RectDuctArea => [("风管宽 a(m)", "0.8"), ("风管高 b(m)", "0.4"), ("总长度 L(m)", "28.5"), ("数量", "1"), ("附加系数", "1.0")],
            WizardKind::ElecWire => [("平面管长(m)", "36.4"), ("立管数量(处)", "5"), ("单处立管高(m)", "1.9"), ("箱体预留(m)", "1.0"), ("导线根数", "3")],
            WizardKind::RoomDecoration3 => [("房间净长 L(m)", "5.4"), ("房间净宽 W(m)", "4.2"), ("房间净高 H(m)", "2.8"), ("扣门面积(m²)", "1.89"), ("扣窗面积(m²)", "4.32")],
            WizardKind::CeilingArea => [("房间长 L(m)", "5.4"), ("房间宽 W(m)", "4.2"), ("扣洞/柱面积(m²)", "0"), ("跌级/灯槽长(m)", "12.0"), ("灯槽展开宽(m)", "0.25")],
            WizardKind::StairFinish => [("梯段宽 B(m)", "1.2"), ("踏步宽 b(m)", "0.28"), ("踏步高 h(m)", "0.16"), ("踏步级数", "10"), ("损耗系数", "1.03")],
            WizardKind::RebarWeight => [("构件名称", "KL1纵筋"), ("单根净长 L(m)", "6.0"), ("锚固弯钩(m)", "1.4"), ("直径 d(mm)", "20"), ("根数 n", "4")],
            WizardKind::StirrupWeight => [("截面宽 b(mm)", "300"), ("截面高 h(mm)", "600"), ("保护层 c(mm)", "25"), ("直径 d(mm)", "8"), ("箍筋根数", "28")],
        }
    }

    pub fn build_rows(&self, level: u8, v: &[String; 5]) -> Vec<CalcRow> {
        let g = |i: usize| -> String { let s = v[i].trim(); if s.is_empty() { "0".into() } else { s.to_string() } };
        let mut rows = match self {
            WizardKind::PitEarthwork => {
                let (a, b, c, h, k) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Civil, "", "放坡基坑挖土方",
                    format!("PRISMOID({a}+2*{c}[下长], {b}+2*{c}[下宽], {a}+2*{c}+2*{k}*{h}[上长], {b}+2*{c}+2*{k}*{h}[上宽], {h}[挖深])"), "1", "m³", format!("c={c}, K={k}"))]
            }
            WizardKind::PadFoundation => {
                let (a, b, h1, top, h2) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Civil, "", "独立基础混凝土",
                    format!("{a}*{b}*{h1}[下阶] + PRISMOID({a},{b},{top},{top},{h2})[上阶棱台]"), "1", "m³", "四棱台独基")]
            }
            WizardKind::BrickWall => {
                let (l, h, d, door, win) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Civil, "", "砌体墙工程量",
                    format!("({l}*{h}[毛墙] - {door}[扣门] - {win}[扣窗]) * {d}[墙厚]"), "1", "m³", "扣门窗洞口")]
            }
            WizardKind::ConcreteSlab => {
                let (l, w, h, cnt, loss) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Civil, "", "现浇混凝土板",
                    format!("{l}*{w}*{h}[单块] * {cnt}[块数] * {loss}[系数]"), "1", "m³", "楼板/垫层")]
            }
            WizardKind::PipeInsulation => {
                let (d, delta, hlen, r, rh) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Mep, "", "管道绝热保温",
                    format!("PIPE_INSU({d}[外径], {delta}[保温厚], {hlen}[水平]+{r}*{rh}[立管])"), "1", "m³", "1.033绝热系数")]
            }
            WizardKind::RectDuctArea => {
                let (a, b, l, cnt, k) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Mep, "", "矩形风管展开面积",
                    format!("({a}+{b})*2[周长] * {l}[长] * {cnt}[数量] * {k}[系数]"), "1", "m²", "镀锌钢板风管")]
            }
            WizardKind::ElecWire => {
                let (hlen, r, rh, res, n) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Mep, "", "电气配管配线",
                    format!("({hlen}[平面] + {r}*{rh}[立管] + {res}[预留]) * {n}[根数]"), "1", "m", "强弱电穿线")]
            }
            WizardKind::RoomDecoration3 => {
                let (l, w, h, door, win) = (g(0), g(1), g(2), g(3), g(4));
                vec![
                    CalcRow::item(level, Specialty::Decoration, "", "房间地面面积", format!("{l}*{w}[长x宽]"), "1", "m²", "装修三件套"),
                    CalcRow::item(level, Specialty::Decoration, "", "房间踢脚线", format!("(({l}+{w})*2[周长]-0.9[门]) * 0.15[150高]"), "1", "m²", "装修三件套"),
                    CalcRow::item(level, Specialty::Decoration, "", "房间墙面涂料", format!("({l}+{w})*2*{h}[周长x高] - {door}[门] - {win}[窗]"), "1", "m²", "装修三件套"),
                ]
            }
            WizardKind::CeilingArea => {
                let (l, w, ded, cl, cw) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Decoration, "", "天棚吊顶面积",
                    format!("{l}*{w}[净面积] - {ded}[扣减] + {cl}*{cw}[灯槽展开]"), "1", "m²", "含灯槽展开")]
            }
            WizardKind::StairFinish => {
                let (bw, sw, sh, n, loss) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Decoration, "", "台阶/踏步饰面",
                    format!("{bw}[梯宽] * ({sw}+{sh})[踏+踢] * {n}[级数] * {loss}[损耗]"), "1", "m²", "石材/地砖踏步")]
            }
            WizardKind::RebarWeight => {
                let name = if v[0].trim().is_empty() { "钢筋".to_string() } else { v[0].trim().to_string() };
                let (l, anc, d, n) = (g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Rebar, "", name,
                    format!("({l}[净长]+{anc}[锚固]) * REBAR_W({d}) * {n}[根数]"), "1", "kg", format!("0.00617*{d}^2"))]
            }
            WizardKind::StirrupWeight => {
                let (b, h, c, d, n) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(level, Specialty::Rebar, "", "矩形箍筋",
                    format!("((({b}-2*{c})*2+({h}-2*{c})*2+2*11.9*{d})/1000)[单根长m] * REBAR_W({d}) * {n}[根]"), "1", "kg", "135度抗震弯钩")]
            }
        };
        for r in &mut rows { r.review_status = ReviewStatus::FormulaOnly; }
        rows
    }
}

/// 全部内置向导模板的元数据（数据化清单，供 UI/审计列举）。
pub fn builtin_template_metas() -> Vec<TemplateMeta> {
    WizardKind::all().iter().map(|k| k.metadata()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slab() -> CustomTemplate {
        CustomTemplate {
            name: "现浇板".into(),
            unit: "m³".into(),
            formula_template: "{长}*{宽}*{厚}[板厚]*{块数}".into(),
            params: vec![
                TemplateParam::new("长", "板长", "6", "m"),
                TemplateParam::new("宽", "板宽", "4", "m"),
                TemplateParam::new("厚", "板厚", "0.12", "m"),
                TemplateParam::new("块数", "块数", "", "块"),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn parse_params_extracts_dedupes_and_skips_positional() {
        let params = parse_params_from_formula("{长}*{宽}*{长}+{1}+{ 厚 }[注释]+{}+{未闭合");
        let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["长", "宽", "厚"]);
        assert!(params.iter().all(|p| p.label == p.name && p.default_value.is_empty() && p.unit.is_empty()));
        assert!(parse_params_from_formula("5*0.24").is_empty());
    }

    #[test]
    fn render_custom_template_by_name_label_default_and_unknown() {
        let tpl = slab();
        // 按参数名取值；未填走默认值；无默认值走 0
        let mut values = HashMap::new();
        values.insert("长".to_string(), "5".to_string());
        assert_eq!(render_custom_template(&tpl, &values), "5*4*0.12[板厚]*0");
        // 按 label 取值、空值视为未填
        let mut values = HashMap::new();
        values.insert("板宽".to_string(), "3.5".to_string());
        values.insert("长".to_string(), "  ".to_string());
        values.insert("块数".to_string(), "2".to_string());
        assert_eq!(tpl.render_with_values(&values), "6*3.5*0.12[板厚]*2");
        // 位置值渲染兼容旧调用
        assert_eq!(tpl.render_formula(&["5".into()]), "5*4*0.12[板厚]*0");
        // 公式含未定义占位：先查 values，查不到为 0；{n} 按顺序
        let tpl2 = CustomTemplate {
            name: "x".into(),
            formula_template: "{1}+{损耗}+{未定义}".into(),
            params: vec![TemplateParam::new("长", "长", "6", "m")],
            ..Default::default()
        };
        let mut values = HashMap::new();
        values.insert("损耗".to_string(), "1.02".to_string());
        assert_eq!(render_custom_template(&tpl2, &values), "6+1.02+0");
        let rows = tpl.build_rows_with_values(1, &values);
        assert_eq!(rows[0].review_status, ReviewStatus::FormulaOnly);
    }

    #[test]
    fn sync_params_preserves_existing_metadata() {
        let mut tpl = slab();
        tpl.formula_template = "{宽}*{厚}*{损耗系数}".into();
        tpl.sync_params_from_formula();
        let names: Vec<&str> = tpl.params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["宽", "厚", "损耗系数"], "删长/块数、加损耗系数、按公式顺序");
        assert_eq!(tpl.params[0].label, "板宽");
        assert_eq!(tpl.params[1].default_value, "0.12");
        assert_eq!(tpl.params[1].unit, "m");
        assert_eq!(tpl.params[2].label, "损耗系数");
    }

    #[test]
    fn old_fields_json_deserializes_into_params() {
        let old = r#"{"id":"T1","name":"板","unit":"m³","formula_template":"{长}*{宽}",
            "fields":[{"label":"长","default_value":"6","unit":"m"},
                      {"label":"宽","default_value":"4","unit":"m"}]}"#;
        let tpl: CustomTemplate = serde_json::from_str(old).expect("旧 fields 应可读入 params");
        assert_eq!(tpl.params.len(), 2);
        assert_eq!(tpl.params[0].name, "", "旧数据无 name");
        assert_eq!(tpl.params[0].effective_name(), "长", "label 充当参数名");
        assert_eq!(tpl.render_formula(&[]), "6*4");
        tpl.validate().unwrap();
        // 无 params 的旧工程（仅公式字面量）同样可加载
        let bare: CustomTemplate =
            serde_json::from_str(r#"{"name":"旧","formula_template":"5*0.24"}"#).unwrap();
        assert!(bare.params.is_empty());
        assert_eq!(bare.render_formula(&[]), "5*0.24");
    }

    #[test]
    fn validate_rejects_duplicate_and_bad_default() {
        let mut tpl = slab();
        tpl.validate().unwrap();
        tpl.params.push(TemplateParam::new("长", "另一个长", "1", "m"));
        assert!(tpl.validate().unwrap_err().contains("重复"));
        let mut tpl = slab();
        tpl.params[0].default_value = "abc**".into();
        assert!(tpl.validate().is_err());
        let mut tpl = slab();
        tpl.params[0] = TemplateParam::default();
        assert!(tpl.validate().is_err(), "参数名与 label 不能全空");
    }
}
