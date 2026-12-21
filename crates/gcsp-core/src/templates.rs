use crate::Specialty;

#[derive(Debug, Clone)]
pub struct FormulaTemplate {
    pub title: &'static str,
    pub specialty: Specialty,
    pub default_name: &'static str,
    pub formula: &'static str,
    pub count_expr: &'static str,
    pub unit: &'static str,
    pub note: &'static str,
}

pub fn builtin_templates() -> Vec<FormulaTemplate> {
    vec![
        FormulaTemplate {
            title: "土建: 放坡基坑土方",
            specialty: Specialty::Civil,
            default_name: "基坑挖土方",
            formula: "PRISMOID(10.0+2*0.3[下口长], 8.0+2*0.3[下口宽], 10.0+2*0.3+2*0.5*2.0[上口长], 8.0+2*0.3+2*0.5*2.0[上口宽], 2.0[挖深])",
            count_expr: "1",
            unit: "m³",
            note: "四面放坡 K=0.5, 工作面 c=0.3m",
        },
        FormulaTemplate {
            title: "土建: 四棱台独立基础",
            specialty: Specialty::Civil,
            default_name: "独立基础混凝土",
            formula: "2.4*2.4*0.3[下阶长方体] + PRISMOID(2.4, 2.4, 0.8, 0.8, 0.25)[上阶棱台]",
            count_expr: "1",
            unit: "m³",
            note: "C30 现浇砼",
        },
        FormulaTemplate {
            title: "土建: 外墙砖砌体(扣门窗)",
            specialty: Specialty::Civil,
            default_name: "一层外墙砌筑",
            formula: "(12.6+8.4)*2*3.0[毛墙面积] - 1.5*2.1[扣除大门] - 1.8*1.5*4[扣除窗户]",
            count_expr: "0.24[240墙厚]",
            unit: "m³",
            note: "实心砖/加气块",
        },
        FormulaTemplate {
            title: "水电: 管道绝热保温",
            specialty: Specialty::Mep,
            default_name: "给水管橡塑保温",
            formula: "PIPE_INSU(0.108[DN100外径m], 0.030[保温厚30mm], 45.5[水平管]+3.6*2[立管])",
            count_expr: "1",
            unit: "m³",
            note: "按1.033绝热规范系数",
        },
        FormulaTemplate {
            title: "水电: 矩形风管面积",
            specialty: Specialty::Mep,
            default_name: "镀锌钢板风管",
            formula: "(0.8+0.4)*2[周长] * 28.5[风管长度]",
            count_expr: "1",
            unit: "m²",
            note: "800x400 风管",
        },
        FormulaTemplate {
            title: "水电: 电气配管配线",
            specialty: Specialty::Mep,
            default_name: "照明穿线 BV-2.5",
            formula: "(36.4[平面管长] + (3.2-1.3)*5[开关立管] + 0.5*2[配电箱预留])",
            count_expr: "3[3根线]",
            unit: "m",
            note: "平面量长+竖向立管+预留",
        },
        FormulaTemplate {
            title: "装修: 地面地砖铺贴",
            specialty: Specialty::Decoration,
            default_name: "客厅地砖铺贴",
            formula: "5.4*4.2[主客厅] + 1.2*2.4[门厅过道]",
            count_expr: "1.02[含2%损耗]",
            unit: "m²",
            note: "800x800 玻化砖",
        },
        FormulaTemplate {
            title: "装修: 墙面乳胶漆",
            specialty: Specialty::Decoration,
            default_name: "室内墙面乳胶漆",
            formula: "(5.4+4.2)*2*2.8[周长x净高] - 0.9*2.1[门] - 2.4*1.8[窗]",
            count_expr: "1",
            unit: "m²",
            note: "一底两面",
        },
        FormulaTemplate {
            title: "钢筋: 纵筋长度与理论重",
            specialty: Specialty::Rebar,
            default_name: "KL1 上部通长筋",
            formula: "(6.0[净跨] + 2*35*0.020[两端22G101锚固]) * REBAR_W(20)",
            count_expr: "4[4根]",
            unit: "kg",
            note: "HRB400 Φ20, 理论重0.00617*d^2",
        },
    ]
}