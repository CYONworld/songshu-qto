use crate::{CalcRow, Specialty};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardKind {
    PitEarthwork,
    PadFoundation,
    BrickWall,
    PipeInsulation,
    RoomDecoration3,
    RebarWeight,
}

impl WizardKind {
    pub fn all() -> [WizardKind; 6] {
        [
            WizardKind::PitEarthwork,
            WizardKind::PadFoundation,
            WizardKind::BrickWall,
            WizardKind::PipeInsulation,
            WizardKind::RoomDecoration3,
            WizardKind::RebarWeight,
        ]
    }

    pub fn title(&self) -> &'static str {
        match self {
            WizardKind::PitEarthwork => "土建·放坡基坑",
            WizardKind::PadFoundation => "土建·四棱台独基",
            WizardKind::BrickWall => "土建·墙体扣门窗",
            WizardKind::PipeInsulation => "水电·管道保温",
            WizardKind::RoomDecoration3 => "装修·房间三件套",
            WizardKind::RebarWeight => "钢筋·下料重量",
        }
    }

    pub fn fields(&self) -> [(&'static str, &'static str); 5] {
        match self {
            WizardKind::PitEarthwork => [
                ("垫层长 a(m)", "10.0"), ("垫层宽 b(m)", "8.0"), ("工作面 c(m)", "0.3"),
                ("挖深 H(m)", "2.0"), ("放坡系数 K", "0.5"),
            ],
            WizardKind::PadFoundation => [
                ("底板长 A(m)", "2.4"), ("底板宽 B(m)", "2.4"), ("底阶高 h1(m)", "0.3"),
                ("顶面宽 a(m)", "0.8"), ("棱台高 h2(m)", "0.25"),
            ],
            WizardKind::BrickWall => [
                ("墙中心总长 L(m)", "42.0"), ("墙高 H(m)", "3.0"), ("墙厚 d(m)", "0.24"),
                ("扣门总面积(m²)", "3.15"), ("扣窗总面积(m²)", "10.8"),
            ],
            WizardKind::PipeInsulation => [
                ("管道外径 D(m)", "0.108"), ("保温厚度 δ(m)", "0.030"), ("水平管长(m)", "45.5"),
                ("立管数量(根)", "2"), ("单根立管高(m)", "3.6"),
            ],
            WizardKind::RoomDecoration3 => [
                ("房间净长 L(m)", "5.4"), ("房间净宽 W(m)", "4.2"), ("房间净高 H(m)", "2.8"),
                ("扣门面积(m²)", "1.89"), ("扣窗面积(m²)", "4.32"),
            ],
            WizardKind::RebarWeight => [
                ("构件名称", "KL1纵筋"), ("单根净长 L(m)", "6.0"), ("两端锚固加长(m)", "1.4"),
                ("钢筋直径 d(mm)", "20"), ("根数 n(根)", "4"),
            ],
        }
    }

    pub fn build_rows(&self, level: u8, v: &[String; 5]) -> Vec<CalcRow> {
        let g = |i: usize| -> String {
            let s = v[i].trim();
            if s.is_empty() { "0".into() } else { s.to_string() }
        };
        match self {
            WizardKind::PitEarthwork => {
                let (a, b, c, h, k) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(
                    level, Specialty::Civil, "", "放坡基坑挖土方",
                    format!("PRISMOID({a}+2*{c}[下长], {b}+2*{c}[下宽], {a}+2*{c}+2*{k}*{h}[上长], {b}+2*{c}+2*{k}*{h}[上宽], {h}[挖深])"),
                    "1", "m³", format!("工作面c={c}, 放坡K={k}"),
                )]
            }
            WizardKind::PadFoundation => {
                let (a, b, h1, top, h2) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(
                    level, Specialty::Civil, "", "独立基础混凝土",
                    format!("{a}*{b}*{h1}[下阶长方体] + PRISMOID({a},{b},{top},{top},{h2})[上阶四棱台]"),
                    "1", "m³", "参数化独立基础",
                )]
            }
            WizardKind::BrickWall => {
                let (l, h, d, door, win) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(
                    level, Specialty::Civil, "", "砌体墙工程量",
                    format!("{l}*{h}[毛墙面积] - {door}[扣门] - {win}[扣窗]"),
                    format!("{d}[墙厚]"), "m³", "扣除门窗洞口",
                )]
            }
            WizardKind::PipeInsulation => {
                let (d, delta, hlen, risers, rh) = (g(0), g(1), g(2), g(3), g(4));
                vec![CalcRow::item(
                    level, Specialty::Mep, "", "管道绝热保温体积",
                    format!("PIPE_INSU({d}[管外径], {delta}[保温厚], {hlen}[水平管]+{risers}*{rh}[立管])"),
                    "1", "m³", "含1.033绝热系数",
                )]
            }
            WizardKind::RoomDecoration3 => {
                let (l, w, h, door, win) = (g(0), g(1), g(2), g(3), g(4));
                vec![
                    CalcRow::item(level, Specialty::Decoration, "", "房间地面工程量", format!("{l}*{w}[长x宽]"), "1", "m²", "房间三件套-地面"),
                    CalcRow::item(level, Specialty::Decoration, "", "房间踢脚线面积", format!("({l}+{w})*2[房间周长] - 0.9[扣门宽]"), "0.15[150高踢脚]", "m²", "房间三件套-踢脚"),
                    CalcRow::item(level, Specialty::Decoration, "", "房间墙面抹灰/乳胶漆", format!("({l}+{w})*2*{h}[周长x净高] - {door}[扣门] - {win}[扣窗]"), "1", "m²", "房间三件套-墙面"),
                ]
            }
            WizardKind::RebarWeight => {
                let name = if v[0].trim().is_empty() { "钢筋".to_string() } else { v[0].trim().to_string() };
                let (l, anc, d, n) = (g(1), g(2), g(3), g(4));
                vec![CalcRow::item(
                    level, Specialty::Rebar, "", name,
                    format!("({l}[净长] + {anc}[锚固弯钩]) * REBAR_W({d})"),
                    format!("{n}[根数]"), "kg", format!("理论重 0.00617*{d}^2"),
                )]
            }
        }
    }
}