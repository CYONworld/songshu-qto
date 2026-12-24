use crate::{CalcRow, ProjectDoc, ReviewStatus, Specialty};
use serde::{Deserialize, Serialize};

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

/// 自定义公式模板的一个输入字段。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct TemplateField {
    pub label: String,
    #[serde(default)]
    pub default_value: String,
    #[serde(default)]
    pub unit: String,
}

/// 用户自定义公式模板（持久化到 ProjectDoc.custom_templates）。
/// formula_template 中用 `{字段名}` 或 `{1}`..`{n}`（按 fields 顺序）占位。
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
    #[serde(default)]
    pub fields: Vec<TemplateField>,
    #[serde(default)]
    pub note: String,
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

    /// 用字段值渲染公式；values 缺失/为空时回退字段默认值，再缺失回退 "0"。
    pub fn render_formula(&self, values: &[String]) -> String {
        let mut out = self.formula_template.clone();
        for (i, f) in self.fields.iter().enumerate() {
            let v = values
                .get(i)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    let d = f.default_value.trim();
                    if d.is_empty() { "0" } else { d }
                });
            if !f.label.trim().is_empty() {
                out = out.replace(&format!("{{{}}}", f.label.trim()), v);
            }
            out = out.replace(&format!("{{{}}}", i + 1), v);
        }
        out
    }

    /// 基本校验：名称/公式非空，且占位符以 1 代入后公式语法可解析。
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("自定义模板名称不能为空".into());
        }
        if self.formula_template.trim().is_empty() {
            return Err("自定义模板公式不能为空".into());
        }
        let probe = self.render_formula(&vec!["1".to_string(); self.fields.len()]);
        match crate::formula::parse_formula(&probe) {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err("自定义模板公式为空".into()),
            Err(e) => Err(format!("自定义模板公式语法错误: {e}")),
        }
    }

    pub fn build_rows(&self, level: u8, values: &[String]) -> Vec<CalcRow> {
        let mut row = CalcRow::item(
            level,
            self.specialty,
            "",
            if self.name.trim().is_empty() { "自定义项目" } else { self.name.trim() },
            self.render_formula(values),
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
    ProjectDoc { schema_version: 2, project_name: clean_name, expr_decimals: expr_d, total_decimals: total_d, rows, drawings: Vec::new(), measurements: Vec::new(), mappings: Vec::new(), custom_templates: Vec::new() }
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
