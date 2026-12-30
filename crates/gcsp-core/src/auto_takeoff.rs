//! 自动算量单一生成逻辑（beta.15 步骤 1+3 核心算法）。
//!
//! 把原 app 层两条入口（`generate_geo_rows` 几何识别 /
//! `generate_component_rows` 按构件汇总）的核心规则收敛到 core 一处：
//! app 只负责把 cad 候选/图层量测映射成本模块的输入结构体（core 不依赖
//! gcsp-cad，避免循环依赖），再调用 [`apply_auto_takeoff`] 一次落入
//! [`ProjectDoc`]（清旧行 + 量测 upsert + 追加计算行树）。
//!
//! 结算口径（用户纠正口径，全模块统一）：
//! - 墙按墙厚分组、每组一行体积 m³：
//!   `(中心线长合计×层高-该组门窗洞口面积)×墙厚`，洞口按门窗规格
//!   宽×高×樘数扣；墙中心线长只计一次（双线墙不得按图层线长翻倍，
//!   输入即中心线长，见 [`AutoWallInput::centerline_length_m`]）；
//! - 柱 m³ = 截面合计×柱高（按柱高分组）；梁 m³ = 长×宽×高（按宽×高
//!   规格分组，组内长合计）；
//! - 门窗每规格（类别+宽×高）一行，单位樘，公式 = 个数（引用个数
//!   量测保持追溯），洞口面积只作墙体/抹灰扣减量测、不作结算行；
//! - 墙体抹灰 m² 与墙体积 m³ 分行、分名称/特征标注（双面可调）；
//! - 房间地面/踢脚/墙面 m² 复用 [`crate::build_room_rows`] 联动行；
//! - 上游（墙网/洞口连通分析）已算好的洞口扣减体积、墙柱重叠
//!   扣减体积经 [`AutoWallInput::opening_deduction_m3`] /
//!   [`AutoWallInput::column_overlap_deduction_m3`] 直接在墙体积
//!   公式中明示扣减；给了洞口扣减体积时体积公式不再重复扣洞口
//!   面积（防双扣），抹灰仍按洞口面积 m² 扣；
//! - 门窗编号（[`AutoDoorWindowInput::spec_code`]，如 `M0921`）
//!   显示在行名中并参与分组；
//! - 缺层高/墙厚工程参数时默认值可用，但生成行备注与 warnings
//!   必须标「待补参数」，不得悄悄用默认值（见
//!   [`AutoTakeoffParams::storey_height_needs_parameter`]）；
//! - 洞口扣减不得把任一墙组扣成负数：每组按毛墙面（中心线长×
//!   层高）封顶，超额按其他组剩余毛墙面比例分摊，仍超额部分
//!   警告且不扣；墙体积/抹灰公式统一 `MAX(0,...)` 下限 0；
//! - 墙厚归并：距最近常用厚（100/120/180/200/240/250/300/370）
//!   ≤30mm 时归并该常用厚（如 270→250、320→300，等距取较小者），
//!   远离常用厚保留原厚分组，两者均警告「待核对」；
//! - 门窗规格宽按 50mm 模数归并（如 731→750、975/981→1000），
//!   洞口面积按归并后规格宽计，行备注保留原宽；
//! - 洞口按挂载墙厚归组（beta.27）：`wall_thickness_m` 为挂载
//!   墙厚，洞口只扣该墙厚组（无该组墙时不串扣其他组、警告
//!   未扣）；`unmounted=true` 为明确未挂载到任何墙段（如外窗
//!   未落墙），仍按樘计数但不扣墙体积/抹灰并警告；
//! - 房间覆盖率自检（beta.27）：输入带图幅建筑面积估算时，
//!   房间净面积合计占比 <60% 警告漏房间；房名噪声
//!   （F/S/DT9/FM1 等编号）改「房间N」并警告。
//! - 分幅/标准层（beta.29 A2/A4）：[`AutoTakeoffParams::scope_tag`]
//!   区分同一图纸的多个分幅，行备注标记「来源图纸 D01〔tag〕」
//!   （tag 空保持旧格式），清理旧行按完整标记匹配、同图不同 tag
//!   互不删，量测标签带 tag 防 upsert 串幅（量测编号仍
//!   `D01_M001` 格式）；[`AutoTakeoffParams::floor_count`] 为同型
//!   楼层件数，>1 时生成行件数列 `count_expr = floor_count`；
//!   每幅一个根分部，分部名带 tag/楼层信息。
//! - 墙材质（beta.29 A3）：[`AutoWallInput::material`] 区分砌体/
//!   混凝土/未知，混凝土墙生成「混凝土墙体积」行进混凝土墙分部、
//!   不进砌体分部，未知材质单独分部并标待核对，不冒充砌体。
//! - 井道（beta.29 A6）：房间净面积 < 阈值（默认 2m²，见
//!   [`AutoTakeoffParams::shaft_area_threshold_m2`]）默认按井道/
//!   待核对处理、不生成装修行并警告；人工确认是真房间时
//!   [`AutoRoomInput::force_decoration`] 勾回生成。
//! - 房间装修汇总（beta.31 C1）：「房间装修」分部下按类型分
//!   「地面工程/踢脚线工程/墙面工程」三个可展开分组（默认折叠，
//!   组小计即该类汇总值）；逐间明细为组内子行（备注带
//!   [`crate::SUMMARY_DETAIL_MARK`]，不参与小计/汇总/清单聚合），
//!   组末「地面汇总/踢脚线汇总/墙面汇总」为结算行，公式引用
//!   逐间子行变量求和，不双计；子行在导出计算书/审计表附表
//!   中逐间列示。同型楼层件数只乘汇总行，子行保持单层量。
//! - 墙体抹灰分部（beta.31 C3）：各墙组抹灰 m² 行统一进独立
//!   「墙体抹灰工程」分部，不再混在砌体/混凝土/未知墙分部内，
//!   砌体工程小计只含砌体墙体积 m³（用户疑「砌体平方」即旧
//!   小计同列 m³+m² 所致，砌体行本身恒 m³）。
//!
//! - 防双扣/分摊/完整性/回填校验（Hardy 评审 E2–E5）：人工
//!   扣减带类型（构造柱/门窗/其他）与来源键，生成时与本段
//!   已自动扣明细（洞口/柱重叠/构造柱，含分摊标记与来源键，
//!   见 [`SegmentDeductionDetail`] 与段记录 `auto_deductions`）
//!   比对重合，同源确定双扣、同类可能双扣均警告标待核对；
//!   组级分摊量（构造柱/组级洞口/柱重叠）在公式与备注统一
//!   标「分摊」；逐段洞口完整性明示（完整/未完整/分摊/不一
//!   致），组级差异阈值收紧到舍入级
//!   [`GROUP_DIFF_ROUNDING_TOL_M3`]；段 ID 回填人工状态前过
//!   端点/长度校验（[`refill_segment_state`] /
//!   [`expand_split_segment_leaves`]），不过标待核对不静默套用。
//! - 逐笔行（v1.3.0）：[`AutoWallInput::segment_id`] 非空的墙段
//!   一段一行（L2 组小计行 + L3 逐段行，行名含段 ID/墙厚/长，
//!   公式长×(逐段高度或净高)×厚−本段洞口扣减−本段柱重叠−
//!   构造柱按段长分摊−人工扣减，来源绑定段 ID/端点/标记，
//!   未确认段标待核对）；无段 ID 保持原分组单行（金标不变），
//!   同组无段 ID 余段合并「无段ID汇总」行。逐笔和与组总量
//!   对账（无逐段高度/人工扣减/单段下限 0 时严格相等，差异
//!   在组小计备注明示）。人工扣减
//!   （[`AutoWallInput::manual_deduction_m3`]）与自动扣减分开
//!   记账、公式明示。调用方只有组级柱重叠总量时用
//!   [`distribute_column_overlap_deduction_by_length`] 按段长
//!   分摊，禁止全压第一段；洞口只给组级面积、构造柱组级
//!   扣减在逐笔模式内同样按段长分摊并警告。抹灰仍按组行
//!   m²（逐段抹灰未做）。
//!
//! 防双入口重复计量：所有生成行备注统一带 [`AUTO_TAKEOFF_MARK`]；
//! [`clear_auto_takeoff_rows`] 同时清理新标记与旧两入口标记
//! （[`LEGACY_GEO_MARK`] / [`LEGACY_COMPONENT_MARK`]），人工覆盖/锁定行
//! 保留待人工处理。重复生成 = 先清后加 + 量测按标签 upsert，行数不变。

use crate::door_window::{
    DoorWindowKind, normalize_spec_code, parse_door_window_code, spec_code_key,
};
use crate::rooms::{
    RoomCoverageCheck, RoomLinkInput, build_room_rows, check_room_coverage, is_room_name_noise,
};
use crate::{
    AutoDeductionDetail, AutoDeductionKind, CalcRow, ManualDeductionKind,
    ManualDeductionOverlapCheck, MeasureKind, MeasurementRecord, OpeningDeductionCompleteness,
    ProjectDoc, ReviewStatus, RowKind, SUMMARY_DETAIL_MARK, Specialty, WALL_SEGMENT_RULE_VERSION,
    WallSegmentRecord, check_manual_deduction_overlap, is_summary_detail_row,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// 自动算量统一标记：本模块生成的每一行（分组行+明细行）备注都带此标记，
/// 是防重复计量的唯一识别依据，app 不得再自创标记。
pub const AUTO_TAKEOFF_MARK: &str = "[自动算量]";
/// 旧入口标记：几何识别生成行（beta.9 `generate_geo_rows`）。
pub const LEGACY_GEO_MARK: &str = "[几何识别]";
/// 旧入口标记：按构件汇总生成行（`generate_component_rows`）。
pub const LEGACY_COMPONENT_MARK: &str = "[自动生成:构件汇总]";

/// 墙材质（beta.29 A3）：决定墙体积行进哪个分部、行名口径。
/// 旧输入无此字段默认 [`WallMaterial::Masonry`]（既有口径不变）；
/// app 识别出剪力墙/混凝土墙时传 [`WallMaterial::Concrete`]，
/// 判不准传 [`WallMaterial::Unknown`]（单独分部标待核对，
/// 不得默认冒充砌体计入砌体量）。
#[derive(
    Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash, Default,
)]
pub enum WallMaterial {
    /// 砌体墙（默认，旧口径）：「砌体墙体积」进砌体工程分部
    #[default]
    Masonry,
    /// 混凝土剪力墙（beta.5）：「混凝土剪力墙体积」进混凝土
    /// 墙工程分部，与普通混凝土墙分行分组（cad
    /// `WallMaterialClass::ShearWall` 映射至此）
    ShearWall,
    /// 混凝土墙：「混凝土墙体积」进混凝土墙工程分部
    Concrete,
    /// 材质未知/待指认：单独分部、行名/备注标待核对，
    /// 不计入砌体/混凝土工程量（cad `Unassigned` 映射至此）
    Unknown,
}

impl WallMaterial {
    /// 中文标签（行名/量测标签/警告用）
    pub fn label(&self) -> &'static str {
        match self {
            WallMaterial::Masonry => "砌体",
            WallMaterial::ShearWall => "混凝土剪力墙",
            WallMaterial::Concrete => "混凝土",
            WallMaterial::Unknown => "材质待核对",
        }
    }

    /// 所属分部（level 1 分组行）名
    pub fn section_name(&self) -> &'static str {
        match self {
            WallMaterial::Masonry => "砌体工程",
            WallMaterial::ShearWall | WallMaterial::Concrete => "混凝土墙工程",
            WallMaterial::Unknown => "墙工程（材质待核对）",
        }
    }

    /// 是否混凝土类（剪力墙/混凝土墙）
    pub fn is_concrete(&self) -> bool {
        matches!(self, WallMaterial::ShearWall | WallMaterial::Concrete)
    }
}

/// 一段墙的输入。`centerline_length_m` 必须是墙**中心线**长（双线墙取
/// 两线中线、单线墙取线长），不是图层线长合计——后者会把双线墙算双倍。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoWallInput {
    /// 中心线长（m）
    pub centerline_length_m: f64,
    /// 墙厚（m）；None = 用参数默认墙厚。分组按 mm 归整（240/120 分行）
    #[serde(default)]
    pub thickness_m: Option<f64>,
    /// 来源图层（追溯标注用，可空）
    #[serde(default)]
    pub layer: String,
    /// 来源说明（如候选编号/位置，可空）
    #[serde(default)]
    pub source_label: String,
    /// 已算好的门窗洞口扣减体积（m³，如洞口面积×墙厚、或墙网
    /// 分析跨洞口连通后算得的净扣减）。>0 时墙体积公式明示
    /// `-X[扣门窗洞口体积]` 直接扣减，且**不再**按门窗洞口面积
    /// 重复扣体积（防双扣；抹灰仍扣洞口面积 m²）。0 = 未提供，
    /// 按既有口径由门窗规格洞口面积扣。旧数据默认 0。
    #[serde(default)]
    pub opening_deduction_m3: f64,
    /// 已算好的墙柱重叠扣减体积（m³，墙与柱重叠部分不重复计量）。
    /// >0 时墙体积公式明示 `-X[扣柱重叠体积]`；不影响抹灰 m²。
    /// 0 = 未提供/无重叠。旧数据默认 0。
    #[serde(default)]
    pub column_overlap_deduction_m3: f64,
    /// 墙材质（beta.29 A3）：混凝土墙不进砌体分部、未知标待核对。
    /// 旧数据默认砌体（既有口径不变）。
    #[serde(default)]
    pub material: WallMaterial,
    /// 材质判定依据（beta.5，cad `material_basis` 透传）：进
    /// 逐笔行备注与段记录，供审计材质为何如此判定。旧数据空串。
    #[serde(default)]
    pub material_basis: String,
    /// 排除原因（beta.5，cad `exclusion_reason` 透传）：非空
    /// 表示本段默认应排除（楼梯/孤立簇/S-参照重复等）；若仍
    /// 被传入算量，core 按材质待核对单独成行并警告，不按
    /// 砌体/混凝土计（防误勾双计）。旧数据为空串。
    #[serde(default)]
    pub exclusion_reason: String,
    /// 稳定段 ID（v1.3.0，如墙网 `W001`）：非空时本段进入
    /// 逐笔行模式——一段一行生成计算行（行名含段 ID/墙厚/长，
    /// 来源绑定段 ID），同材质同墙厚组保留组小计行；为空保持
    /// 原分组行为（金标口径不变）。同一次输入内段 ID 应唯一，
    /// 重复时警告并以 `#n` 区分量测标签。不得含 `[]`/控制字符
    /// （公式注释用）。旧数据默认空串。
    #[serde(default)]
    pub segment_id: String,
    /// 段端点 a（v1.3.0，图纸原始坐标，与墙网 `WallSegment.a`
    /// 同系）：逐笔行来源定位用，不参与计量。旧数据默认 None。
    #[serde(default)]
    pub segment_a: Option<(f64, f64)>,
    /// 段端点 b（v1.3.0），见 `segment_a`。
    #[serde(default)]
    pub segment_b: Option<(f64, f64)>,
    /// 段标记标签（v1.3.0，如墙网 `flags` 的
    /// 桥接/延伸/修剪/T交点分段/碎段/洞口宽超段长/自由端）：
    /// 进逐笔行备注/特征，异常标记另汇总警告。旧数据默认空。
    #[serde(default)]
    pub segment_flags: Vec<String>,
    /// 逐段墙高（m，v1.3.0）：Some 时逐笔公式用此高度
    /// （已是该段计量高度，core 不再扣梁高——调用方给净高
    /// 还是毛高须自行统一并在来源说明中明示）；None 用组
    /// 净高口径（砌体层高-梁高、其余层高）。旧数据默认 None。
    #[serde(default)]
    pub height_m: Option<f64>,
    /// 本段是否已人工确认（v1.3.0）：false 时逐笔行标
    /// 「待核对：本段未确认」并警告。默认 false（不悄悄
    /// 视为已确认），调用方确认后显式置 true。
    #[serde(default)]
    pub confirmed: bool,
    /// 人工扣减体积（m³，v1.3.0）：与自动扣减（洞口/柱
    /// 重叠/构造柱）分开记账，逐笔公式明示 `-X[人工扣减]`，
    /// 不得混入 `opening_deduction_m3` 等自动扣减字段。
    /// 必须 ≥0（人工增量不在此字段表达）。旧数据默认 0。
    #[serde(default)]
    pub manual_deduction_m3: f64,
    /// 人工扣减说明（v1.3.0）：扣减 >0 时应填写理由，
    /// 进逐笔行备注；为空时警告。旧数据默认空串。
    #[serde(default)]
    pub manual_deduction_note: String,
    /// 人工扣减类型（构造柱/门窗/其他，Hardy 评审 E2）：与
    /// 本段同类自动扣减比对防双扣。旧数据默认「其他」。
    #[serde(default)]
    pub manual_deduction_kind: ManualDeductionKind,
    /// 人工扣减来源键（如 `GZ1`/`C1515`，E2）：与自动扣减
    /// 来源键相等即确定双扣。旧数据默认空串。
    #[serde(default)]
    pub manual_deduction_source_key: String,
    /// 柱重叠扣减是否为组级分摊量（E3）：经
    /// [`distribute_column_overlap_deduction_by_length`] 分摊
    /// 写入时为 true，公式/备注标「分摊」；逐段实测写入为
    /// false，标「本段」。旧数据默认 false。
    #[serde(default)]
    pub column_overlap_apportioned: bool,
    /// 本段洞口扣减是否已逐段完整给出（E4）：Some(true)=完整
    /// （0 表示确认无洞口），Some(false)=明确未完整，None=
    /// 未声明（core 按逐段和与组级洞口量对账推断，推断不出
    /// 标未声明待核对）。旧数据默认 None。
    #[serde(default)]
    pub opening_deduction_complete: Option<bool>,
    /// 本段洞口的具体来源标识（门窗编号等，E2）：进自动扣
    /// 明细 `source_keys`，供人工扣减来源键精确比对。
    #[serde(default)]
    pub opening_source_keys: Vec<String>,
    /// 人工拆分来源段 ID（E5/F）：非空表示本段是拆分叶段，
    /// 生成行段记录保留此来源，重新生成按拆分叶段展开。
    #[serde(default)]
    pub split_parent: String,
    /// 人工改墙厚（m，1.3.0 第3批）：Some 时本段按此墙厚
    /// 分组计量（`thickness_m` 仍为图示/识别墙厚，供回填
    /// 校验比对），`opening_deduction_m3` 按新旧厚比例换算
    /// （输入口径为图示厚下的洞口体积）；None 用图示厚。
    /// 旧数据默认 None。
    #[serde(default)]
    pub manual_thickness_m: Option<f64>,
}

impl AutoWallInput {
    pub fn new(centerline_length_m: f64, thickness_m: f64) -> Self {
        Self {
            centerline_length_m,
            thickness_m: Some(thickness_m),
            layer: String::new(),
            source_label: String::new(),
            opening_deduction_m3: 0.0,
            column_overlap_deduction_m3: 0.0,
            material: WallMaterial::Masonry,
            material_basis: String::new(),
            exclusion_reason: String::new(),
            segment_id: String::new(),
            segment_a: None,
            segment_b: None,
            segment_flags: Vec::new(),
            height_m: None,
            confirmed: false,
            manual_deduction_m3: 0.0,
            manual_deduction_note: String::new(),
            manual_deduction_kind: ManualDeductionKind::Other,
            manual_deduction_source_key: String::new(),
            column_overlap_apportioned: false,
            opening_deduction_complete: None,
            opening_source_keys: Vec::new(),
            split_parent: String::new(),
            manual_thickness_m: None,
        }
    }

    /// 本段实际计量墙厚（m）：人工改厚优先，否则图示厚；
    /// 两者皆无时 None（生成时用默认墙厚）。
    pub fn effective_thickness_m(&self) -> Option<f64> {
        self.manual_thickness_m
            .filter(|v| v.is_finite() && *v > 0.0)
            .or(self.thickness_m)
    }

    /// 标人工改墙厚（m，见 `manual_thickness_m` 字段口径）。
    pub fn with_manual_thickness_m(mut self, thickness_m: f64) -> Self {
        self.manual_thickness_m = Some(thickness_m);
        self
    }

    /// 标稳定段 ID 与端点（v1.3.0 逐笔行模式，见字段说明）。
    /// 端点为图纸原始坐标；无端点传 None。
    pub fn with_segment(
        mut self,
        segment_id: impl Into<String>,
        segment_a: Option<(f64, f64)>,
        segment_b: Option<(f64, f64)>,
    ) -> Self {
        self.segment_id = segment_id.into();
        self.segment_a = segment_a;
        self.segment_b = segment_b;
        self
    }

    /// 标段标记标签（v1.3.0，如墙网 `WallSegment.flags`）。
    pub fn with_segment_flags(mut self, flags: Vec<String>) -> Self {
        self.segment_flags = flags;
        self
    }

    /// 标逐段墙高（m，v1.3.0，见 `height_m` 字段口径）。
    pub fn with_height_m(mut self, height_m: f64) -> Self {
        self.height_m = Some(height_m);
        self
    }

    /// 标本段已人工确认（v1.3.0，默认未确认标待核对）。
    pub fn with_confirmed(mut self, confirmed: bool) -> Self {
        self.confirmed = confirmed;
        self
    }

    /// 挂人工扣减（m³ + 说明，v1.3.0，与自动扣减分开记账）。
    /// 类型重置为「其他」、来源键清空——带类型/来源键的扣减
    /// 用 [`Self::with_manual_deduction_typed`]（E2 防双扣）。
    pub fn with_manual_deduction(mut self, deduction_m3: f64, note: impl Into<String>) -> Self {
        self.manual_deduction_m3 = deduction_m3;
        self.manual_deduction_note = note.into();
        self.manual_deduction_kind = ManualDeductionKind::Other;
        self.manual_deduction_source_key = String::new();
        self
    }

    /// 挂带类型与来源键的人工扣减（E2 防双扣）：生成时与本段
    /// 已自动扣明细比对，同类/同源重合警告并标待核对。
    pub fn with_manual_deduction_typed(
        mut self,
        deduction_m3: f64,
        kind: ManualDeductionKind,
        source_key: impl Into<String>,
        note: impl Into<String>,
    ) -> Self {
        self.manual_deduction_m3 = deduction_m3;
        self.manual_deduction_kind = kind;
        self.manual_deduction_source_key = source_key.into();
        self.manual_deduction_note = note.into();
        self
    }

    /// 声明本段洞口扣减完整性（E4，见字段说明）。
    pub fn with_opening_deduction_complete(mut self, complete: bool) -> Self {
        self.opening_deduction_complete = Some(complete);
        self
    }

    /// 标人工拆分来源段 ID（拆分叶段，见 `split_parent`）。
    pub fn with_split_parent(mut self, split_parent: impl Into<String>) -> Self {
        self.split_parent = split_parent.into();
        self
    }

    /// 标墙材质（混凝土/未知，见 [`WallMaterial`]）。
    pub fn with_material(mut self, material: WallMaterial) -> Self {
        self.material = material;
        self
    }

    /// 挂材质判定依据与排除原因（beta.5，cad 透传）。
    pub fn with_material_basis(
        mut self,
        material_basis: impl Into<String>,
        exclusion_reason: impl Into<String>,
    ) -> Self {
        self.material_basis = material_basis.into();
        self.exclusion_reason = exclusion_reason.into();
        self
    }

    /// 挂已算好的洞口扣减体积（m³），见字段说明（防与洞口面积双扣）。
    pub fn with_opening_deduction_m3(mut self, deduction_m3: f64) -> Self {
        self.opening_deduction_m3 = deduction_m3;
        self
    }

    /// 挂已算好的墙柱重叠扣减体积（m³，逐段实测口径，
    /// 非分摊；组级总量须经
    /// [`distribute_column_overlap_deduction_by_length`] 分摊）。
    pub fn with_column_overlap_deduction_m3(mut self, deduction_m3: f64) -> Self {
        self.column_overlap_deduction_m3 = deduction_m3;
        self.column_overlap_apportioned = false;
        self
    }
}

/// 组级扣减总量按段长比例分摊到各段（v1.3.0）：调用方只有
/// 组级总量（如墙网 `column_overlap_deduction_m3` 全组一个数）
/// 而逐笔行需要本段扣减时用此分摊，**禁止把总量全压第一段**
/// （第一段公式扣减失真、其余段虚高，逐段复核无从对账）。
///
/// 返回与 `segment_lengths_m` 等长的分摊量，合计与 `total_m3`
/// 严格相等（末段取余数吸收浮点误差）。`total_m3` 非正/非
/// 有限时全零；段长非正/非有限按零权重，全零权重时等分
/// （保总量不丢失，调用方应先校验段长）。
pub fn apportion_deduction_by_length(total_m3: f64, segment_lengths_m: &[f64]) -> Vec<f64> {
    if segment_lengths_m.is_empty() {
        return Vec::new();
    }
    if !total_m3.is_finite() || total_m3 <= 0.0 {
        return vec![0.0; segment_lengths_m.len()];
    }
    let weights: Vec<f64> = segment_lengths_m
        .iter()
        .map(|l| if l.is_finite() && *l > 0.0 { *l } else { 0.0 })
        .collect();
    let weight_sum: f64 = weights.iter().sum();
    let mut shares: Vec<f64> = if weight_sum > 0.0 {
        weights.iter().map(|w| total_m3 * w / weight_sum).collect()
    } else {
        vec![total_m3 / segment_lengths_m.len() as f64; segment_lengths_m.len()]
    };
    // 末段取余数：分摊合计与总量严格相等（对账不差浮点尾数）
    let assigned: f64 = shares[..shares.len() - 1].iter().sum();
    let last = shares.len() - 1;
    shares[last] = total_m3 - assigned;
    shares
}

/// 把组级墙柱重叠扣减总量按段长比例分摊写入各段输入
/// （v1.3.0）：覆盖各段原 `column_overlap_deduction_m3`
/// （组总量模式与逐段已算模式二选一，勿混用）。调用方只有
/// 墙网组级 `column_overlap_deduction_m3` 时必须经此分摊
/// 再生成逐笔行，禁止全压第一段。分摊规则见
/// [`apportion_deduction_by_length`]。
pub fn distribute_column_overlap_deduction_by_length(walls: &mut [AutoWallInput], total_m3: f64) {
    let lengths: Vec<f64> = walls.iter().map(|w| w.centerline_length_m).collect();
    let shares = apportion_deduction_by_length(total_m3, &lengths);
    for (wall, share) in walls.iter_mut().zip(shares) {
        wall.column_overlap_deduction_m3 = share;
        // E3：分摊量必须可识别，公式/备注统一标「分摊」，
        // 不得冒充本段实测柱重叠。
        wall.column_overlap_apportioned = total_m3 > 1e-9;
    }
}

/// 段 ID 回填校验的候选新段（E5）：重新识别出的同 ID 墙段
/// 几何。端点为图纸原始坐标（与旧段记录同系），长度/墙厚为米。
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentRefillCandidate {
    pub id: String,
    pub a: Option<(f64, f64)>,
    pub b: Option<(f64, f64)>,
    pub length_m: f64,
    pub thickness_m: f64,
}

impl SegmentRefillCandidate {
    pub fn from_wall(wall: &AutoWallInput) -> Self {
        Self {
            id: wall.segment_id.trim().to_string(),
            a: wall.segment_a,
            b: wall.segment_b,
            length_m: wall.centerline_length_m,
            thickness_m: wall.thickness_m.unwrap_or(0.0),
        }
    }

    pub fn from_record(record: &WallSegmentRecord) -> Self {
        Self {
            id: record.id.clone(),
            a: record.a,
            b: record.b,
            length_m: record.length_m,
            thickness_m: record.thickness_m,
        }
    }
}

/// 段 ID 回填校验结果（E5）：`applicable=false` 表示旧人工
/// 状态不得套用到新段（标待核对、人工扣减/逐段高度/确认
/// 不回填），`reasons` 逐条说明不过的原因。
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentRefillValidation {
    pub applicable: bool,
    pub reasons: Vec<String>,
    /// 新旧段长差（m，新-旧）；无可比长度时 None
    pub length_diff_m: Option<f64>,
    /// 端点最大移位（米制等效，按旧段长/旧端点距换算）；
    /// 无端点几何时 None
    pub max_endpoint_shift_m: Option<f64>,
}

impl SegmentRefillValidation {
    pub fn is_ok(&self) -> bool {
        self.applicable
    }

    /// 待核对说明（不过时拼进段标记/备注/状态栏）。
    pub fn pending_note(&self) -> String {
        if self.applicable {
            String::new()
        } else {
            format!("回填待核对：{}", self.reasons.join("；"))
        }
    }
}

/// 回填校验段长容差下限（m）：新旧段长差超过
/// `max(此值, 旧长×1%)` 判段已变、旧人工状态不套用。
pub const SEGMENT_REFILL_LENGTH_TOL_M: f64 = 0.02;
/// 回填校验端点移位容差下限（m，等效米制）：任一端点移位
/// 超过 `max(此值, 旧长×1%)` 判段已移位。
pub const SEGMENT_REFILL_ENDPOINT_TOL_M: f64 = 0.02;
/// 回填校验墙厚容差（m）：墙厚差超过此值判段已变。
pub const SEGMENT_REFILL_THICKNESS_TOL_M: f64 = 0.0015;

fn refill_length_tol(old_length_m: f64) -> f64 {
    SEGMENT_REFILL_LENGTH_TOL_M.max(old_length_m.abs() * 0.01)
}

fn finite_pt(pt: Option<(f64, f64)>) -> Option<(f64, f64)> {
    pt.filter(|(x, y)| x.is_finite() && y.is_finite())
}

/// 段 ID 回填校验（Hardy 评审 E5）：段 ID 相同不等于同一段
/// ——重新识别后同 ID 段可能已移位/变长（墙网排序赋值），
/// 旧人工扣减/逐段高度/确认套到新段会扣错墙。套用前校验
/// 端点（允许 a/b 互换）与段长/墙厚，任一不过即不套用并
/// 标待核对。旧记录无人工状态时恒过（无可套用）。
pub fn validate_segment_refill(
    old: &WallSegmentRecord,
    candidate: &SegmentRefillCandidate,
) -> SegmentRefillValidation {
    let mut reasons: Vec<String> = Vec::new();
    let mut length_diff_m = None;
    let mut max_endpoint_shift_m = None;
    if old.id.trim() != candidate.id.trim() {
        reasons.push(format!(
            "段 ID 不一致（旧 {} / 新 {}）",
            old.id.trim(),
            candidate.id.trim()
        ));
        return SegmentRefillValidation {
            applicable: false,
            reasons,
            length_diff_m,
            max_endpoint_shift_m,
        };
    }
    if !old.has_manual_state() {
        return SegmentRefillValidation {
            applicable: true,
            reasons,
            length_diff_m,
            max_endpoint_shift_m,
        };
    }
    // 段长校验
    if old.length_m.is_finite() && old.length_m > 0.0 && candidate.length_m.is_finite() {
        let diff = candidate.length_m - old.length_m;
        length_diff_m = Some(diff);
        if diff.abs() > refill_length_tol(old.length_m) {
            reasons.push(format!(
                "段长已变（旧 {:.3}m / 新 {:.3}m，差 {:+.3}m 超容差 {:.3}m）",
                old.length_m,
                candidate.length_m,
                diff,
                refill_length_tol(old.length_m)
            ));
        }
    } else {
        reasons.push("旧段记录无有效段长，无法校验回填".to_string());
    }
    // 墙厚校验（两者都有效时）
    if old.thickness_m.is_finite()
        && old.thickness_m > 0.0
        && candidate.thickness_m.is_finite()
        && candidate.thickness_m > 0.0
        && (candidate.thickness_m - old.thickness_m).abs() > SEGMENT_REFILL_THICKNESS_TOL_M
    {
        reasons.push(format!(
            "墙厚已变（旧 {:.3}m / 新 {:.3}m）",
            old.thickness_m, candidate.thickness_m
        ));
    }
    // 端点校验：旧有几何而新无（或反之）无法确认同一段
    let (oa, ob) = (finite_pt(old.a), finite_pt(old.b));
    let (na, nb) = (finite_pt(candidate.a), finite_pt(candidate.b));
    match (oa, ob, na, nb) {
        (Some(oa), Some(ob), Some(na), Some(nb)) => {
            let old_span_raw = ((ob.0 - oa.0).powi(2) + (ob.1 - oa.1).powi(2)).sqrt();
            if old_span_raw <= 1e-9 {
                reasons.push("旧段端点重合，无法校验回填".to_string());
            } else {
                // 原始坐标→米等效比例（旧段长/旧端点距）
                let scale = if old.length_m.is_finite() && old.length_m > 0.0 {
                    old.length_m / old_span_raw
                } else {
                    0.0
                };
                let dist = |p: (f64, f64), q: (f64, f64)| {
                    ((p.0 - q.0).powi(2) + (p.1 - q.1).powi(2)).sqrt() * scale
                };
                let direct = dist(oa, na).max(dist(ob, nb));
                let swapped = dist(oa, nb).max(dist(ob, na));
                let shift = direct.min(swapped);
                max_endpoint_shift_m = Some(shift);
                let tol = SEGMENT_REFILL_ENDPOINT_TOL_M.max(old.length_m.abs() * 0.01);
                if shift > tol {
                    reasons.push(format!(
                        "段端点已移位（最大移位 {shift:.3}m 超容差 {tol:.3}m）"
                    ));
                }
            }
        }
        (Some(_), Some(_), _, _) => {
            reasons.push("新段无端点几何，无法校验与旧段是否同一段".to_string());
        }
        _ => {
            reasons.push("旧段记录无端点几何，无法校验与新段是否同一段".to_string());
        }
    }
    SegmentRefillValidation {
        applicable: reasons.is_empty(),
        reasons,
        length_diff_m,
        max_endpoint_shift_m,
    }
}

/// 把旧段人工状态回填到新段输入（E5）：先过
/// [`validate_segment_refill`]，通过才套用确认/人工扣减
/// （含类型/来源键）/逐段高度/拆分来源；不过则**不套用**
/// 任何人工状态，本段强制未确认并加「回填待核对」标记，
/// 返回校验结果供 UI 明示（不静默套用、也不静默丢弃）。
pub fn refill_segment_state(
    wall: &mut AutoWallInput,
    old: &WallSegmentRecord,
) -> SegmentRefillValidation {
    let candidate = SegmentRefillCandidate::from_wall(wall);
    let validation = validate_segment_refill(old, &candidate);
    if validation.applicable {
        wall.confirmed = old.confirmed;
        wall.manual_deduction_m3 = old.manual_deduction_m3;
        wall.manual_deduction_note = old.manual_deduction_note.clone();
        wall.manual_deduction_kind = old.manual_deduction_kind;
        wall.manual_deduction_source_key = old.manual_deduction_source_key.clone();
        if old.height_m.is_some() {
            wall.height_m = old.height_m;
        }
        // 人工改墙厚回填（第3批）：校验比对的是图示厚
        // （old.thickness_m vs 新段图示厚），人工厚不参与
        // 校验、只套用，洞口扣减在生成时按比例换算
        if old.manual_thickness_m.is_some() {
            wall.manual_thickness_m = old.manual_thickness_m;
        }
        if !old.split_parent.trim().is_empty() {
            wall.split_parent = old.split_parent.clone();
        }
    } else {
        wall.confirmed = false;
        if !wall.segment_flags.iter().any(|f| f == "回填待核对") {
            wall.segment_flags.push("回填待核对".to_string());
        }
    }
    validation
}

/// 人工拆分叶段回填校验（E5/F）：父段重新识别后，叶段合计
/// 长须与父段长在容差内、叶段端点须落在父段线上（投影在
/// 父段跨度内、横向偏移小），否则叶段人工状态不展开套用。
pub fn validate_split_segment_refill(
    parent: &SegmentRefillCandidate,
    leaves: &[WallSegmentRecord],
) -> SegmentRefillValidation {
    let mut reasons: Vec<String> = Vec::new();
    let mut length_diff_m = None;
    if leaves.len() < 2 {
        reasons.push(format!("拆分叶段不足 2 段（{} 段）", leaves.len()));
    }
    for leaf in leaves {
        if leaf.split_parent.trim() != parent.id.trim() {
            reasons.push(format!(
                "叶段 {} 拆分来源 {} 与父段 {} 不一致",
                leaf.id, leaf.split_parent, parent.id
            ));
        }
    }
    let leaf_total: f64 = leaves.iter().map(|l| l.length_m.max(0.0)).sum();
    if parent.length_m.is_finite() && parent.length_m > 0.0 {
        let diff = leaf_total - parent.length_m;
        length_diff_m = Some(diff);
        if diff.abs() > refill_length_tol(parent.length_m) {
            reasons.push(format!(
                "叶段合计长已变（叶合计 {leaf_total:.3}m / 父段 {:.3}m，差 {diff:+.3}m）",
                parent.length_m
            ));
        }
    } else {
        reasons.push("父段无有效段长，无法校验拆分回填".to_string());
    }
    // 叶段端点落在父段线上（原始坐标，横向偏移按父段比例换米）
    if let (Some(pa), Some(pb)) = (finite_pt(parent.a), finite_pt(parent.b)) {
        let d = (pb.0 - pa.0, pb.1 - pa.1);
        let span_raw = (d.0 * d.0 + d.1 * d.1).sqrt();
        if span_raw > 1e-9 {
            let dir = (d.0 / span_raw, d.1 / span_raw);
            let scale = if parent.length_m > 0.0 {
                parent.length_m / span_raw
            } else {
                0.0
            };
            for leaf in leaves {
                for pt in [finite_pt(leaf.a), finite_pt(leaf.b)].into_iter().flatten() {
                    let rel = (pt.0 - pa.0, pt.1 - pa.1);
                    let t = (rel.0 * dir.0 + rel.1 * dir.1) / span_raw;
                    let lateral_m = (rel.0 * -dir.1 + rel.1 * dir.0).abs() * scale;
                    if !(-0.02..=1.02).contains(&t)
                        || lateral_m > SEGMENT_REFILL_ENDPOINT_TOL_M.max(0.05)
                    {
                        reasons.push(format!(
                            "叶段 {} 端点不在父段线上（投影 {t:.2}、横向偏移 {lateral_m:.3}m）",
                            leaf.id
                        ));
                        break;
                    }
                }
            }
        }
    } else if leaves.iter().any(|l| l.has_manual_state()) {
        reasons.push("父段无端点几何，无法校验拆分叶段位置".to_string());
    }
    SegmentRefillValidation {
        applicable: reasons.is_empty(),
        reasons,
        length_diff_m,
        max_endpoint_shift_m: None,
    }
}

/// 按拆分叶段展开父段输入（F）：校验通过时每叶段按叶长比例
/// 分父段长/洞口扣减、端点沿父段插值、回填叶段人工状态
/// （人工扣减含类型/来源键、逐段高度、确认）；校验不过时
/// 只返回父段本身（未确认+「回填待核对」标记，叶段人工
/// 状态不套用），校验结果供 UI 明示。
pub fn expand_split_segment_leaves(
    parent: &AutoWallInput,
    leaves: &[WallSegmentRecord],
) -> (Vec<AutoWallInput>, SegmentRefillValidation) {
    let candidate = SegmentRefillCandidate::from_wall(parent);
    let validation = validate_split_segment_refill(&candidate, leaves);
    if !validation.applicable {
        let mut wall = parent.clone();
        wall.confirmed = false;
        if !wall.segment_flags.iter().any(|f| f == "回填待核对") {
            wall.segment_flags.push("回填待核对".to_string());
        }
        return (vec![wall], validation);
    }
    let mut sorted: Vec<&WallSegmentRecord> = leaves.iter().collect();
    if let (Some(pa), Some(pb)) = (parent.segment_a, parent.segment_b) {
        let d = (pb.0 - pa.0, pb.1 - pa.1);
        let denom = d.0 * d.0 + d.1 * d.1;
        sorted.sort_by(|x, y| {
            let proj = |sg: &WallSegmentRecord| match (sg.a, sg.b) {
                (Some(p), Some(q)) if denom > 0.0 => {
                    (((p.0 + q.0) / 2.0 - pa.0) * d.0 + ((p.1 + q.1) / 2.0 - pa.1) * d.1) / denom
                }
                _ => 0.0,
            };
            proj(x).total_cmp(&proj(y))
        });
    }
    let leaf_total: f64 = sorted.iter().map(|l| l.length_m.max(0.0)).sum();
    let mut cum = 0.0f64;
    let mut out: Vec<AutoWallInput> = Vec::new();
    for leaf in sorted {
        let frac = if leaf_total > 0.0 {
            leaf.length_m.max(0.0) / leaf_total
        } else {
            1.0 / leaves.len() as f64
        };
        let (p0, p1) = match (parent.segment_a, parent.segment_b) {
            (Some(pa), Some(pb)) => {
                let d = (pb.0 - pa.0, pb.1 - pa.1);
                let p0 = (pa.0 + d.0 * cum, pa.1 + d.1 * cum);
                cum += frac;
                (Some(p0), Some((pa.0 + d.0 * cum, pa.1 + d.1 * cum)))
            }
            _ => {
                cum += frac;
                (leaf.a, leaf.b)
            }
        };
        let mut flags = parent.segment_flags.clone();
        if !flags.iter().any(|f| f == "人工拆分") {
            flags.push("人工拆分".to_string());
        }
        let mut wall = AutoWallInput::new(
            parent.centerline_length_m * frac,
            parent.thickness_m.unwrap_or(0.0),
        )
        .with_segment(leaf.id.clone(), p0, p1)
        .with_segment_flags(flags)
        .with_confirmed(leaf.confirmed)
        .with_manual_deduction_typed(
            leaf.manual_deduction_m3,
            leaf.manual_deduction_kind,
            leaf.manual_deduction_source_key.clone(),
            leaf.manual_deduction_note.clone(),
        )
        .with_split_parent(parent.segment_id.clone());
        // 父段未给墙厚（用默认墙厚分组）时叶段同样不给，
        // 不得写 0 厚导致生成校验失败
        wall.thickness_m = parent.thickness_m;
        wall.material = parent.material;
        wall.layer = parent.layer.clone();
        wall.source_label = format!("{}（人工拆分叶段{}）", parent.source_label, leaf.id);
        wall.opening_deduction_m3 = parent.opening_deduction_m3 * frac;
        // 叶段人工改墙厚保留（洞口扣减仍为图示厚口径，
        // 生成时按新旧厚比例换算）
        wall.manual_thickness_m = leaf.manual_thickness_m;
        wall.opening_deduction_complete = parent.opening_deduction_complete;
        wall.opening_source_keys = parent.opening_source_keys.clone();
        if let Some(h) = leaf.height_m {
            wall = wall.with_height_m(h);
        }
        out.push(wall);
    }
    (out, validation)
}

/// 一组同截面柱的输入。`section_area_m2_each` 为**单根**截面面积；
/// app 若只有截面合计，用 [`AutoColumnInput::from_total`] 换算，避免
/// 把合计再乘个数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoColumnInput {
    /// 单根截面面积（m²）
    pub section_area_m2_each: f64,
    /// 根数
    #[serde(default = "default_one_u32")]
    pub count: u32,
    /// 柱高（m）；None = 用参数柱高（默认层高）
    #[serde(default)]
    pub height_m: Option<f64>,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
}

impl AutoColumnInput {
    pub fn new(section_area_m2_each: f64, count: u32) -> Self {
        Self {
            section_area_m2_each,
            count,
            height_m: None,
            layer: String::new(),
            source_label: String::new(),
        }
    }

    /// 由截面合计 + 根数构造（图层汇总口径）：单根 = 合计/根数，
    /// 生成时截面合计量测仍还原为原合计，不重复乘个数。
    pub fn from_total(total_section_area_m2: f64, count: u32) -> Self {
        let each = if count > 0 {
            total_section_area_m2 / count as f64
        } else {
            0.0
        };
        Self::new(each, count)
    }
}

/// 一组同编号构造柱的输入（beta.35 A8）：GZ 标注按编号计数，
/// 截面宽（沿墙长向）×深（墙厚向）+ 马牙槎总宽（两侧合计，
/// 沿墙长向伸入砌体），柱高单独填。混凝土体积 =
/// (宽+马牙槎总宽)×深×柱高×根数；从砌体扣除与砌体重叠部分
/// (宽+马牙槎总宽)×min(深,墙厚)×柱高×根数，扣到
/// `wall_thickness_m` 对应砌体墙厚组（无该组不串扣、警告；
/// 未指明扣中心线最长砌体组并警告）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoTieColumnInput {
    /// 编号（如 `GZ1`）
    pub code: String,
    #[serde(default = "default_one_u32")]
    pub count: u32,
    /// 截面宽（m，沿墙长向，不含马牙槎）
    pub width_m: f64,
    /// 截面深（m，墙厚向）
    pub depth_m: f64,
    /// 马牙槎总宽（m，两侧合计；0 = 无马牙槎）
    #[serde(default)]
    pub tooth_width_m: f64,
    /// 柱高（m）；None = 砌筑净高（层高-梁高，无梁高按层高）
    #[serde(default)]
    pub height_m: Option<f64>,
    /// 所在墙厚（m）：砌体扣减归组用；None = 未指明
    #[serde(default)]
    pub wall_thickness_m: Option<f64>,
    /// 截面/柱高是否已确认（用户填写/工程参数）；false =
    /// 占位推定（墙厚×墙厚+马牙槎/净高），生成行标待补
    #[serde(default = "default_true")]
    pub section_confirmed: bool,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
}

impl AutoTieColumnInput {
    pub fn new(code: impl Into<String>, count: u32, width_m: f64, depth_m: f64) -> Self {
        Self {
            code: code.into(),
            count,
            width_m,
            depth_m,
            tooth_width_m: 0.0,
            height_m: None,
            wall_thickness_m: None,
            section_confirmed: true,
            layer: String::new(),
            source_label: String::new(),
        }
    }
    /// 单根混凝土截面面积（含马牙槎，m²）
    pub fn section_area_each_m2(&self) -> f64 {
        (self.width_m + self.tooth_width_m) * self.depth_m
    }
}

/// 一组同规格梁的输入：组内长合计 × 宽 × 高。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoBeamInput {
    /// 单根（或本组已合计）梁长（m）；与 `count` 相乘得组内总长
    pub length_m: f64,
    /// 梁宽（m）
    pub width_m: f64,
    /// 梁高（m）
    pub height_m: f64,
    #[serde(default = "default_one_u32")]
    pub count: u32,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
}

impl AutoBeamInput {
    pub fn new(length_m: f64, width_m: f64, height_m: f64) -> Self {
        Self {
            length_m,
            width_m,
            height_m,
            count: 1,
            layer: String::new(),
            source_label: String::new(),
        }
    }
}

/// 一组同规格门/窗的输入（规格宽×高 + 樘数）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoDoorWindowInput {
    pub kind: DoorWindowKind,
    /// 规格宽（m，如 0.9）
    pub width_m: f64,
    /// 规格高（m，如 2.1；平面无高度时 app 传参数/占位高）
    pub height_m: f64,
    /// 樘数
    #[serde(default = "default_one_u32")]
    pub count: u32,
    /// 挂载墙厚（m）：洞口面积只扣该墙厚组；无该组墙时不串扣
    /// 其他组、警告未扣。None = 未指明挂载墙厚（旧口径：扣默认
    /// 墙厚组，无此组扣中心线最长组并在 warnings 明示）
    #[serde(default)]
    pub wall_thickness_m: Option<f64>,
    /// 明确未挂载到任何墙段（beta.27，如外窗距墙过远/墙未识别）：
    /// 仍按规格以樘计数，但洞口面积不扣墙体积/抹灰并警告复核。
    /// 与 `wall_thickness_m=None`（未指明、旧口径推定归组）不同。
    #[serde(default)]
    pub unmounted: bool,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
    /// 门窗编号（如 `M0921`/`FM0921`/`C1515`，来自图纸标注/门窗表）；
    /// 显示在行名中（「门 M0921 900×2100」）并参与分组（同规格
    /// 不同编号分行）。宽/高为 0（平面未量到）时按编号推算补齐；
    /// 编号推算与给定宽高/类别不一致时 warnings 明示待核对，
    /// 不擅自改规格（门窗表尺寸优先，由调用方传入宽高）。
    /// 旧数据无此字段默认 None。
    #[serde(default)]
    pub spec_code: Option<String>,
    /// beta.33 A4 高度是否已确认（编号/门窗表/用户分组填写/工程
    /// 参数）；false=占位默认高，生成行标「待补门窗高度」。
    #[serde(default = "default_true")]
    pub height_confirmed: bool,
}

impl AutoDoorWindowInput {
    pub fn new(kind: DoorWindowKind, width_m: f64, height_m: f64, count: u32) -> Self {
        Self {
            kind,
            width_m,
            height_m,
            count,
            wall_thickness_m: None,
            unmounted: false,
            layer: String::new(),
            source_label: String::new(),
            spec_code: None,
            height_confirmed: true,
        }
    }

    pub fn with_spec_code(mut self, spec_code: impl Into<String>) -> Self {
        let code = normalize_spec_code(&spec_code.into());
        self.spec_code = if code.is_empty() { None } else { Some(code) };
        self
    }

    /// 标挂载墙厚（m）：洞口只扣该墙厚组（墙网络挂载结果）。
    pub fn with_mounted_wall_thickness(mut self, thickness_m: f64) -> Self {
        self.wall_thickness_m = Some(thickness_m);
        self.unmounted = false;
        self
    }

    /// 标未挂载：不扣墙体积/抹灰（见 `unmounted` 字段）。
    pub fn mark_unmounted(mut self) -> Self {
        self.unmounted = true;
        self.wall_thickness_m = None;
        self
    }

    /// 归一后的编号（去空白/大写），无编号或空串为 None。
    pub fn normalized_spec_code(&self) -> Option<String> {
        self.spec_code
            .as_deref()
            .map(normalize_spec_code)
            .filter(|c| !c.is_empty())
    }

    /// 有效规格宽（m）：给定宽 >0 用给定宽（量测/门窗表优先），
    /// 否则按编号推算；都无返回给定值（由生成校验报错）。
    pub fn effective_width_m(&self) -> f64 {
        if self.width_m > 0.0 {
            self.width_m
        } else {
            self.spec_code
                .as_deref()
                .and_then(parse_door_window_code)
                .map(|(_, w, _)| w / 1000.0)
                .unwrap_or(self.width_m)
        }
    }

    /// 有效规格高（m）：规则同 [`Self::effective_width_m`]。
    pub fn effective_height_m(&self) -> f64 {
        if self.height_m > 0.0 {
            self.height_m
        } else {
            self.spec_code
                .as_deref()
                .and_then(parse_door_window_code)
                .map(|(_, _, h)| h / 1000.0)
                .unwrap_or(self.height_m)
        }
    }

    /// 单樘洞口面积（m²），仅作扣减：规格宽先按 50mm 模数归并
    /// （731→750）再×有效高，与生成行洞口扣减口径一致。
    pub fn opening_area_each_m2(&self) -> f64 {
        let width_m = self.effective_width_m();
        if width_m <= 0.0 {
            return width_m * self.effective_height_m();
        }
        normalize_door_window_width_mm(mm(width_m)) as f64 / 1000.0 * self.effective_height_m()
    }
}

/// 一个房间闭合环的输入（地面/踢脚/墙面联动）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoRoomInput {
    pub name: String,
    /// 房间面积（m²）
    pub area_m2: f64,
    /// 房间周长（m，内墙面周长）
    pub perimeter_m: f64,
    /// 门洞宽合计（m）：踢脚线按周长扣此宽；0 = 不扣
    #[serde(default)]
    pub door_width_total_m: f64,
    /// 墙面扣洞口面积（m²，门窗洞口）；0 = 不扣
    #[serde(default)]
    pub opening_area_m2: f64,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub source_label: String,
    /// 人工勾回装修（beta.29 A6）：净面积 < 井道阈值（默认 2m²）
    /// 的房间默认按井道/待核对不生成装修行；人工确认是真房间
    /// （如小卫生间）时置 true 勾回生成。旧数据默认 false。
    #[serde(default)]
    pub force_decoration: bool,
}

impl AutoRoomInput {
    pub fn new(name: impl Into<String>, area_m2: f64, perimeter_m: f64) -> Self {
        Self {
            name: name.into(),
            area_m2,
            perimeter_m,
            door_width_total_m: 0.0,
            opening_area_m2: 0.0,
            layer: String::new(),
            source_label: String::new(),
            force_decoration: false,
        }
    }

    /// 人工勾回：小面积房间也生成装修行（见 `force_decoration`）。
    pub fn with_force_decoration(mut self) -> Self {
        self.force_decoration = true;
        self
    }
}

fn default_one_u32() -> u32 {
    1
}

/// 自动算量参数。数值字段用于生成与预览/校验；`*_expr` 为 Some 时公式
/// 引用该表达式（如工程参数名「层高」）保持参数联动，数值仍须与参数
/// 当前值一致（供洞口超墙等校验）。expr 为 None 时公式写字面量。
///
/// 缺参数明示（评审要求）：层高/墙厚工程参数缺失时默认值可用，
/// 但生成行备注与 warnings 必须标「待补参数」。判定见
/// [`AutoTakeoffParams::storey_height_needs_parameter`] /
/// [`AutoTakeoffParams::default_wall_thickness_needs_parameter`]：
/// 未给参数表达式（expr 为 None，公式只能写字面量/默认值）即
/// 视为参数缺失待补——app 侧 expr 本就只在参数存在时才给；
/// 给了参数表达式才不标。不新增参数字段，避免破坏调用方
/// 结构体字面量构造。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutoTakeoffParams {
    /// 来源图纸 id（如 "D01"），量测 id 前缀与行备注溯源用
    pub drawing_id: String,
    /// 分幅标记（beta.29 A2，如分幅名/楼层名 "一层"）：同一图纸
    /// 多个分幅分别生成时区分来源，行备注标记
    /// 「来源图纸 D01〔scope_tag〕」、量测标签带 tag，清理旧行按
    /// 完整标记匹配（同图不同 tag 互不删）。空 = 整图/旧格式
    /// 「来源图纸 D01」，与旧数据兼容。不得含 〔〕或换行。
    #[serde(default)]
    pub scope_tag: String,
    /// 同型楼层件数（beta.29 A4，标准层）：本幅代表的相同楼层数。
    /// >1 时每条生成明细行件数列 `count_expr = floor_count`
    /// （公式为单层量、件数乘层数）；=1 保持原样（件数 1）。
    /// 旧数据默认 1。
    #[serde(default = "default_one_u32")]
    pub floor_count: u32,
    /// 井道判定阈值（m²，beta.29 A6）：房间净面积 < 此值默认按
    /// 井道/待核对不生成装修行（人工勾回见
    /// [`AutoRoomInput::force_decoration`]）。默认
    /// [`DEFAULT_SHAFT_AREA_THRESHOLD_M2`]（2m²）；置 0 关闭判定
    /// （所有房间都生成装修行）。
    #[serde(default = "default_shaft_area_threshold_m2")]
    pub shaft_area_threshold_m2: f64,
    /// 楼层（写入生成行 floor，可空）
    #[serde(default)]
    pub floor: String,
    /// 层高（m），墙高/房间墙面用
    pub storey_height_m: f64,
    #[serde(default)]
    pub storey_height_expr: Option<String>,
    /// 默认墙厚（m）：墙段未给墙厚、门窗未指明所在墙厚时用
    pub default_wall_thickness_m: f64,
    /// 默认墙厚组的公式表达式（如工程参数「墙厚」）；仅当组墙厚与默认
    /// 墙厚一致（mm 归整）时引用，其余组写字面墙厚
    #[serde(default)]
    pub default_wall_thickness_expr: Option<String>,
    /// 柱高（m）；None = 按层高
    #[serde(default)]
    pub column_height_m: Option<f64>,
    #[serde(default)]
    pub column_height_expr: Option<String>,
    /// 踢脚高（m），房间踢脚用
    pub skirting_height_m: f64,
    #[serde(default)]
    pub skirting_height_expr: Option<String>,
    /// 是否生成墙体抹灰 m² 行（与墙体积 m³ 分行标注）
    #[serde(default = "default_true")]
    pub include_wall_plaster: bool,
    /// 抹灰面数（双面 = 2）
    #[serde(default = "default_plaster_sides")]
    pub plaster_sides: f64,
    /// beta.33 A3 梁高（m）：砌体按砌筑净高=层高-梁高计，
    /// 混凝土/未知墙仍按层高。None=未扣梁高（旧口径）。
    #[serde(default)]
    pub beam_height_m: Option<f64>,
    #[serde(default)]
    pub beam_height_expr: Option<String>,
    /// v1.2.0 层高已由分幅表/用户确认（公式写字面量也不算缺参数）
    #[serde(default)]
    pub storey_height_confirmed: bool,
    /// v1.2.0 抹灰口径开关：false=按净高(层高-梁高，默认)，
    /// true=含梁侧按毛层高。仅砌体墙抹灰受梁高影响。
    #[serde(default)]
    pub plaster_include_beam_side: bool,
}

/// 井道判定默认阈值（m²）：房间净面积 < 2m² 默认井道/待核对。
pub const DEFAULT_SHAFT_AREA_THRESHOLD_M2: f64 = 2.0;

fn default_shaft_area_threshold_m2() -> f64 {
    DEFAULT_SHAFT_AREA_THRESHOLD_M2
}
fn default_true() -> bool {
    true
}
fn default_plaster_sides() -> f64 {
    2.0
}

impl Default for AutoTakeoffParams {
    fn default() -> Self {
        Self {
            drawing_id: "D01".into(),
            scope_tag: String::new(),
            floor_count: 1,
            shaft_area_threshold_m2: DEFAULT_SHAFT_AREA_THRESHOLD_M2,
            floor: String::new(),
            storey_height_m: 3.0,
            storey_height_expr: None,
            default_wall_thickness_m: 0.24,
            default_wall_thickness_expr: None,
            column_height_m: None,
            column_height_expr: None,
            skirting_height_m: 0.1,
            skirting_height_expr: None,
            include_wall_plaster: true,
            plaster_sides: 2.0,
            beam_height_m: None,
            beam_height_expr: None,
            storey_height_confirmed: false,
            plaster_include_beam_side: false,
        }
    }
}

impl AutoTakeoffParams {
    pub fn column_height(&self) -> f64 {
        self.column_height_m.unwrap_or(self.storey_height_m)
    }

    /// 层高是否待补参数：无参数表达式（公式只能写字面量/默认值，
    /// 即工程参数「层高」缺失）。为 true 时用到层高的行标「待补参数」。
    pub fn storey_height_needs_parameter(&self) -> bool {
        !self.storey_height_confirmed
            && self
                .storey_height_expr
                .as_deref()
                .is_none_or(|e| e.trim().is_empty())
    }

    /// 默认墙厚是否待补参数：判定同层高。仅用到默认墙厚
    /// （墙段未给实测墙厚）的墙组行才标，实测墙厚组不标。
    pub fn default_wall_thickness_needs_parameter(&self) -> bool {
        self.default_wall_thickness_expr
            .as_deref()
            .is_none_or(|e| e.trim().is_empty())
    }
}

/// 自动算量全部输入：app 把 cad 候选/量测映射到这里，core 不感知 cad。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AutoTakeoffInput {
    pub params: AutoTakeoffParams,
    #[serde(default)]
    pub walls: Vec<AutoWallInput>,
    #[serde(default)]
    pub columns: Vec<AutoColumnInput>,
    /// beta.35 A8 构造柱（GZ 标注按编号计数）
    #[serde(default)]
    pub tie_columns: Vec<AutoTieColumnInput>,
    #[serde(default)]
    pub beams: Vec<AutoBeamInput>,
    #[serde(default)]
    pub door_windows: Vec<AutoDoorWindowInput>,
    #[serde(default)]
    pub rooms: Vec<AutoRoomInput>,
    /// 图幅建筑面积估算（m²，如 cad 外墙包围盒面积）：房间覆盖率
    /// 自检用，房间净面积合计占比 <60% 警告漏房间。None = 不自检
    /// （不得拿图框面积冒充）。旧数据默认 None。
    #[serde(default)]
    pub estimated_building_area_m2: Option<f64>,
}

/// 生成结果：计算行树 + 量测量测（app 可直接落 doc；或用
/// [`apply_auto_takeoff`] 一步完成清旧/upsert/追加）。
#[derive(Debug, Clone, Default)]
pub struct AutoTakeoffOutput {
    /// 分组行 + 明细行（level 0 根组 / 1 类别组 / 2 明细），备注均带
    /// [`AUTO_TAKEOFF_MARK`] 与来源图纸
    pub rows: Vec<CalcRow>,
    /// 本次生成/更新的量测（按标签 upsert 后的最终形态，id 稳定）；
    /// 公式引用这些 id。洞口面积量测也在内（仅供扣减，不作结算）
    pub measurements: Vec<MeasurementRecord>,
    /// 明细行数（不含分组行；含房间逐间子行与三类汇总行，
    /// 子行不参与聚合、汇总行是结算行，见模块头 C1）
    pub item_count: usize,
    /// 墙体积预览合计（m³，砌体+混凝土+未知材质墙体积之和，
    /// 已乘 `floor_count` 件数；按参数数值算，供状态栏/校验，
    /// 公式为准）
    pub wall_volume_m3: f64,
    /// 门樘数合计 / 窗樘数合计 / 未区分门窗樘数合计
    /// （已乘 `floor_count` 件数，与生成行求值口径一致）
    /// 构造柱根数合计 / 混凝土体积 / 从砌体扣除体积（m³，
    /// 已乘 floor_count 件数口径与生成行一致）
    pub tie_column_count: u32,
    pub tie_column_volume_m3: f64,
    pub tie_column_masonry_deduction_m3: f64,
    pub door_count: u32,
    pub window_count: u32,
    pub door_window_count: u32,
    /// 需人工核对的提示（洞口超墙、洞口归组推定、无墙可扣等）
    pub warnings: Vec<String>,
    /// 房间覆盖率自检结果（输入带建筑面积估算且有房间时有值）
    pub room_coverage: Option<RoomCoverageCheck>,
    /// 因净面积 < 井道阈值未生成装修行的房间名（beta.29 A6，
    /// 默认井道/待核对；warnings 同步明示，勾回见
    /// [`AutoRoomInput::force_decoration`]）
    pub skipped_shaft_rooms: Vec<String>,
    /// [`apply_auto_takeoff`] 清掉的旧自动行数（纯 build 时为 0）
    pub removed_old_rows: usize,
    /// 因人工覆盖/锁定保留的旧自动行数（纯 build 时为 0）
    pub retained_manual_rows: usize,
    /// 逐段扣减明细（E2/E3/E4）：每段已自动扣明细（洞口/
    /// 柱重叠/构造柱，含分摊标记与来源键）、洞口完整性与
    /// 人工扣减重合判定，供 UI 列出防双扣；与逐笔行段记录
    /// `WallSegmentRecord.auto_deductions` 同源。
    pub segment_deductions: Vec<SegmentDeductionDetail>,
}

/// 一段墙的扣减明细汇总（E2/E3/E4，见
/// [`AutoTakeoffOutput::segment_deductions`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentDeductionDetail {
    pub segment_id: String,
    /// 本段已自动扣明细（量为 0 的种类不列）
    pub auto_deductions: Vec<AutoDeductionDetail>,
    pub opening_completeness: OpeningDeductionCompleteness,
    pub manual_deduction_m3: f64,
    pub manual_deduction_kind: ManualDeductionKind,
    pub manual_deduction_source_key: String,
    /// 人工扣减与自动扣减重合判定（防双扣）
    pub manual_overlap: ManualDeductionOverlapCheck,
}

impl SegmentDeductionDetail {
    /// 本段自动扣减合计（m³）。
    pub fn auto_total_m3(&self) -> f64 {
        self.auto_deductions.iter().map(|d| d.amount_m3).sum()
    }

    /// UI 列表文本行：逐条自动扣明细（分摊量带「分摊」）。
    pub fn display_lines(&self) -> Vec<String> {
        self.auto_deductions
            .iter()
            .map(|d| d.display_text())
            .collect()
    }
}

/// 组级差异警告阈值（E4，舍入级）：逐段和/组级量对账差异
/// 超过此值即警告。量取工程量显示 3 位小数的半个舍入单位
/// （0.0005m³），不再用 0.05m³/10% 的宽松阈值掩盖真差异。
pub const GROUP_DIFF_ROUNDING_TOL_M3: f64 = 0.0005;

/// 清旧结果计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClearAutoRowsResult {
    pub removed: usize,
    /// 带自动标记但人工覆盖/锁定而保留的行数
    pub retained_manual: usize,
}

/// 一行是否自动算量生成（含旧两入口标记）。
pub fn is_auto_takeoff_row(row: &CalcRow) -> bool {
    row.note.contains(AUTO_TAKEOFF_MARK)
        || row.note.contains(LEGACY_GEO_MARK)
        || row.note.contains(LEGACY_COMPONENT_MARK)
}

/// 生成行备注的来源标记前缀：tag 空为旧格式
/// `[自动算量] 来源图纸 D01`，tag 非空为
/// `[自动算量] 来源图纸 D01〔tag〕`（beta.29 A2）。
/// app 展示/定位本幅行时用此函数拼标记，不要自创格式。
pub fn auto_takeoff_mark_prefix(drawing_id: &str, scope_tag: &str) -> String {
    let tag = scope_tag.trim();
    if tag.is_empty() {
        format!("{AUTO_TAKEOFF_MARK} 来源图纸 {}", drawing_id.trim())
    } else {
        format!(
            "{AUTO_TAKEOFF_MARK} 来源图纸 {}〔{tag}〕",
            drawing_id.trim()
        )
    }
}

/// 解析行备注中的来源标记：返回 (图纸 id, 分幅 tag)。
/// 旧格式「来源图纸 D01；…」tag 为空串；新格式
/// 「来源图纸 D01〔一层〕；…」tag 为括号内文本。
/// 无「来源图纸 」标记返回 None（旧构件汇总行即此类）。
fn parse_source_mark(note: &str) -> Option<(String, String)> {
    let rest = note.split("来源图纸 ").nth(1)?;
    let id_end = rest
        .find(|c| matches!(c, '〔' | '；' | ';' | ' ' | '，' | ',' | '\n'))
        .unwrap_or(rest.len());
    let drawing_id = rest[..id_end].trim().to_string();
    if drawing_id.is_empty() {
        return None;
    }
    let after = &rest[id_end..];
    let tag = match after.strip_prefix('〔') {
        Some(t) => t.split('〕').next().unwrap_or_default().trim().to_string(),
        None => String::new(),
    };
    Some((drawing_id, tag))
}

/// 清理旧自动行（防双入口重复计量）：新标记、旧 `[几何识别]`、
/// 旧 `[自动生成:构件汇总]` 三种标记一并清，人工覆盖/锁定行保留。
///
/// 图纸+分幅范围（beta.29 A2 完整标记匹配）：新标记与旧几何行备注
/// 带「来源图纸 {id}〔{tag}〕」（tag 空为旧格式无括号），只清
/// 图纸 id 与 tag 都完全相同的行——同图不同 tag 的分幅行互不删，
/// 带 tag 生成不清无 tag 的旧整图行、无 tag 生成也不清带 tag 行。
/// 旧构件汇总的明细行备注只有标记、无图纸 id（旧 app 写法），无法按
/// 图纸区分，故该标记行全清（它本就是单入口生成，清掉由新入口替代）。
/// `drawing_id` 为空时三标记全清（等价 [`clear_all_auto_takeoff_rows`]）。
pub fn clear_auto_takeoff_rows_scoped(
    rows: &mut Vec<CalcRow>,
    drawing_id: &str,
    scope_tag: &str,
) -> ClearAutoRowsResult {
    let drawing_id = drawing_id.trim();
    let scope_tag = scope_tag.trim();
    let scoped = !drawing_id.is_empty();
    let mut result = ClearAutoRowsResult::default();
    rows.retain(|r| {
        let is_legacy_component = r.note.contains(LEGACY_COMPONENT_MARK);
        let is_scoped_auto = (r.note.contains(AUTO_TAKEOFF_MARK)
            || r.note.contains(LEGACY_GEO_MARK))
            && (!scoped
                || parse_source_mark(&r.note)
                    .is_some_and(|(id, tag)| id == drawing_id && tag == scope_tag));
        if !is_legacy_component && !is_scoped_auto {
            return true;
        }
        if r.requires_manual_confirm() {
            result.retained_manual += 1;
            true
        } else {
            result.removed += 1;
            false
        }
    });
    result
}

/// 清理某图纸无 tag（整图/旧格式）的旧自动行；带 tag 的分幅行
/// 不清（完整标记匹配，见 [`clear_auto_takeoff_rows_scoped`]）。
/// `drawing_id` 为空时全清。
pub fn clear_auto_takeoff_rows(rows: &mut Vec<CalcRow>, drawing_id: &str) -> ClearAutoRowsResult {
    clear_auto_takeoff_rows_scoped(rows, drawing_id, "")
}

/// 不分图纸清理全部自动行（新+旧两标记，含所有分幅 tag，
/// 人工覆盖/锁定保留）。
pub fn clear_all_auto_takeoff_rows(rows: &mut Vec<CalcRow>) -> ClearAutoRowsResult {
    clear_auto_takeoff_rows_scoped(rows, "", "")
}

/// 纯生成：输入 + 已有量测（按标签 upsert、id 不冲突分配）→ 行树+量测。
/// 不改任何外部状态；落 doc 用 [`apply_auto_takeoff`]。
pub fn build_auto_takeoff(
    input: &AutoTakeoffInput,
    existing_measurements: &[MeasurementRecord],
) -> Result<AutoTakeoffOutput, String> {
    let p = &input.params;
    validate_params(p)?;
    let drawing_id = p.drawing_id.trim().to_string();
    let scope_tag = p.scope_tag.trim().to_string();
    let floor_count = p.floor_count;
    let mark_prefix = auto_takeoff_mark_prefix(&drawing_id, &scope_tag);
    // 量测标签前缀带 tag（同图多幅量测不串幅 upsert），量测编号
    // 仍为 {drawing_id}_M### 格式（分配器按已有 id 避冲突）
    let meas_prefix = if scope_tag.is_empty() {
        format!("{drawing_id} / 自动算量")
    } else {
        format!("{drawing_id}〔{scope_tag}〕 / 自动算量")
    };
    let floor = p.floor.trim().to_string();
    let storey_expr = expr_or_literal(&p.storey_height_expr, p.storey_height_m);
    let skirting_expr = expr_or_literal(&p.skirting_height_expr, p.skirting_height_m);
    let column_expr = expr_or_literal(&p.column_height_expr, p.column_height());

    let mut meas_alloc = MeasAllocator::new(&drawing_id, existing_measurements);
    let mut warnings: Vec<String> = Vec::new();
    let mut out = AutoTakeoffOutput::default();
    let mut body: Vec<CalcRow> = Vec::new();

    // ---------- 门窗先分组：樘数行数据 + 洞口面积按墙厚组归集 ----------
    // 键 (类别, 宽mm, 高mm, 编号键)：同规格不同编号分行
    struct DwGroup {
        count: u32,
        spec_code: Option<String>,
        code_mismatch: bool,
        /// 归并前原宽（mm，去重）：与规格宽不同时行备注保留原宽
        original_widths_mm: Vec<i64>,
        /// 本组未挂载樘数/洞口面积（不扣墙体积/抹灰，行备注明示）
        unmounted_count: u32,
        unmounted_area_m2: f64,
        height_unconfirmed: bool,
        layers: Vec<String>,
        sources: Vec<String>,
    }
    // 墙厚归并/保留原厚的待核对说明去重（同映射多段墙只警告一次）
    let mut thickness_notes_seen: HashSet<String> = HashSet::new();
    let mut dw_groups: BTreeMap<(DoorWindowKind, i64, i64, String), DwGroup> = BTreeMap::new();
    // 洞口面积按目标墙厚 mm 归集；None 键 = 未指明所在墙厚，待墙分组后定组
    let mut opening_by_thickness: BTreeMap<Option<i64>, f64> = BTreeMap::new();
    // 未挂载洞口合计（警告一次，不扣墙体积/抹灰）
    let (mut unmounted_opening_count, mut unmounted_opening_area) = (0u32, 0.0f64);
    for (i, dw) in input.door_windows.iter().enumerate() {
        // 宽/高为 0 时按编号推算补齐（编号读表），仍无才报错
        let width_m = dw.effective_width_m();
        let height_m = dw.effective_height_m();
        check_positive(&format!("第{}组门窗规格宽", i + 1), width_m)?;
        check_positive(&format!("第{}组门窗规格高", i + 1), height_m)?;
        if dw.count == 0 {
            return Err(format!("第{}组门窗樘数为 0", i + 1));
        }
        if let Some(t) = dw.wall_thickness_m {
            check_positive(&format!("第{}组门窗所在墙厚", i + 1), t)?;
        }
        // 规格宽按 50mm 模数归并分组（731→750、975/981→1000），
        // 洞口面积按归并后规格宽计，原宽留行备注
        let raw_width_mm = mm(width_m);
        let spec_width_mm = normalize_door_window_width_mm(raw_width_mm);
        let spec_code = dw.normalized_spec_code();
        // 编号推算与给定规格/类别不一致：保留给定规格（门窗表优先），明示待核对
        let mut code_mismatch = false;
        if let Some((category, w_mm, h_mm)) = spec_code.as_deref().and_then(parse_door_window_code)
        {
            let kind_mismatch = matches!(
                (dw.kind, category.as_str()),
                (DoorWindowKind::Door, "窗") | (DoorWindowKind::Window, "门")
            );
            if kind_mismatch
                || (spec_width_mm as f64 - w_mm).abs() > 50.0
                || (mm(height_m) as f64 - h_mm).abs() > 50.0
            {
                code_mismatch = true;
                warnings.push(format!(
                    "门窗编号 {} 推算为{}{}×{}，与输入规格 {}×{}（{}）不一致，已按输入规格计量，请按门窗表核对",
                    spec_code.as_deref().unwrap_or_default(),
                    category,
                    w_mm as i64,
                    h_mm as i64,
                    mm(width_m),
                    mm(height_m),
                    dw.kind.label()
                ));
            }
        }
        let code_key = spec_code.as_deref().map(spec_code_key).unwrap_or_default();
        let key = (dw.kind, spec_width_mm, mm(height_m), code_key);
        let g = dw_groups.entry(key).or_insert_with(|| DwGroup {
            count: 0,
            spec_code: None,
            code_mismatch: false,
            original_widths_mm: Vec::new(),
            unmounted_count: 0,
            unmounted_area_m2: 0.0,
            height_unconfirmed: false,
            layers: Vec::new(),
            sources: Vec::new(),
        });
        g.count += dw.count;
        if dw.unmounted {
            g.unmounted_count += dw.count;
            g.unmounted_area_m2 += (spec_width_mm as f64 / 1000.0) * height_m * dw.count as f64;
        }
        if g.spec_code.is_none() {
            g.spec_code = spec_code;
        }
        g.code_mismatch |= code_mismatch;
        g.height_unconfirmed |= !dw.height_confirmed;
        if !g.original_widths_mm.contains(&raw_width_mm) {
            g.original_widths_mm.push(raw_width_mm);
            g.original_widths_mm.sort_unstable();
        }
        push_unique(&mut g.layers, dw.layer.trim());
        push_unique(&mut g.sources, dw.source_label.trim());
        // 洞口按挂载墙厚归组：挂载墙厚与墙段同口径归并，洞口
        // 只扣该墙厚组；未挂载不进任何组（不扣墙体积/抹灰）
        let opening_area = (spec_width_mm as f64 / 1000.0) * height_m * dw.count as f64;
        if dw.unmounted {
            unmounted_opening_count += dw.count;
            unmounted_opening_area += opening_area;
        } else {
            let opening_key = dw.wall_thickness_m.map(|t| {
                let norm = normalize_wall_thickness_mm(mm(t));
                push_thickness_note(&mut warnings, &mut thickness_notes_seen, &norm);
                norm.group_mm
            });
            *opening_by_thickness.entry(opening_key).or_insert(0.0) += opening_area;
        }
        match dw.kind {
            DoorWindowKind::Door => out.door_count += dw.count,
            DoorWindowKind::Window => out.window_count += dw.count,
            DoorWindowKind::DoorWindow => out.door_window_count += dw.count,
        }
    }

    if unmounted_opening_count > 0 {
        warnings.push(format!(
            "未挂载门窗 {unmounted_opening_count} 樘（洞口面积 {unmounted_opening_area:.3}m²）未落到任何墙段，已按樘计数但不扣墙体积/抹灰，请核对墙识别或门窗位置"
        ));
    }

    // ---------- 墙：按墙厚 mm 分组，中心线长合计 ----------
    struct WallGroup {
        centerline_m: f64,
        segments: usize,
        /// 已算好的洞口扣减体积合计（m³，>0 时体积公式直接扣、不再扣洞口面积）
        opening_deduction_m3: f64,
        /// 已算好的墙柱重叠扣减体积合计（m³）
        column_overlap_deduction_m3: f64,
        /// 本组是否有墙段未给墙厚、用了默认墙厚（待补参数判定用）
        used_default_thickness: bool,
        /// 墙厚归并/保留原厚的待核对说明（去重，进组行备注）
        thickness_notes: Vec<String>,
        layers: Vec<String>,
        sources: Vec<String>,
        /// 本组逐段输入（v1.3.0 逐笔行模式用；无段 ID 时不读）
        entries: Vec<AutoWallInput>,
    }
    // 按（材质，墙厚mm）分组：混凝土/未知不与砌体同组（beta.29 A3）
    let mut wall_groups: BTreeMap<(WallMaterial, i64), WallGroup> = BTreeMap::new();
    for (i, w) in input.walls.iter().enumerate() {
        check_positive(&format!("第{}段墙中心线长", i + 1), w.centerline_length_m)?;
        check_non_negative(
            &format!("第{}段墙洞口扣减体积", i + 1),
            w.opening_deduction_m3,
        )?;
        check_non_negative(
            &format!("第{}段墙柱重叠扣减体积", i + 1),
            w.column_overlap_deduction_m3,
        )?;
        // v1.3.0 逐段字段校验：逐段高为正、人工扣减非负、
        // 段 ID 不含公式注释定界符、端点有限
        if let Some(h) = w.height_m {
            check_positive(&format!("第{}段墙逐段墙高", i + 1), h)?;
        }
        check_non_negative(
            &format!("第{}段墙人工扣减体积", i + 1),
            w.manual_deduction_m3,
        )?;
        if w.segment_id
            .chars()
            .any(|c| matches!(c, '[' | ']') || c.is_control())
        {
            return Err(format!(
                "第{}段墙 segment_id 不得含 [] 或控制字符（公式注释用）",
                i + 1
            ));
        }
        for (name, pt) in [("segment_a", w.segment_a), ("segment_b", w.segment_b)] {
            if let Some((x, y)) = pt
                && (!x.is_finite() || !y.is_finite())
            {
                return Err(format!("第{}段墙 {name} 坐标必须为有限数", i + 1));
            }
        }
        if let Some(mt) = w.manual_thickness_m {
            check_positive(&format!("第{}段墙人工改墙厚", i + 1), mt)?;
        }
        let used_default_thickness = w.effective_thickness_m().is_none();
        let t = w
            .effective_thickness_m()
            .unwrap_or(p.default_wall_thickness_m);
        check_positive(&format!("第{}段墙厚", i + 1), t)?;
        // 人工改墙厚（第3批）：洞口扣减输入为图示厚口径体积，
        // 按新旧厚比例换算到实际计量厚（洞口面积不变）；
        // 图示厚缺失（用默认厚）时旧厚取默认厚同口径换算
        let opening_deduction_m3 = match w.manual_thickness_m {
            Some(mt) => {
                let old_t = w.thickness_m.unwrap_or(p.default_wall_thickness_m);
                if old_t.is_finite() && old_t > 0.0 {
                    w.opening_deduction_m3 * mt / old_t
                } else {
                    w.opening_deduction_m3
                }
            }
            None => w.opening_deduction_m3,
        };
        // 墙厚归并最近常用厚（≤30mm）分组，远离保留原厚；均待核对
        let norm = normalize_wall_thickness_mm(mm(t));
        push_thickness_note(&mut warnings, &mut thickness_notes_seen, &norm);
        // beta.5：带排除原因的段若被传入，按材质待核对单独
        // 分组（不按砌体/混凝土计，防误勾双计），警告见下
        let effective_material = if w.exclusion_reason.trim().is_empty() {
            w.material
        } else {
            WallMaterial::Unknown
        };
        let g = wall_groups
            .entry((effective_material, norm.group_mm))
            .or_insert_with(|| WallGroup {
                centerline_m: 0.0,
                segments: 0,
                opening_deduction_m3: 0.0,
                column_overlap_deduction_m3: 0.0,
                used_default_thickness: false,
                thickness_notes: Vec::new(),
                layers: Vec::new(),
                sources: Vec::new(),
                entries: Vec::new(),
            });
        g.centerline_m += w.centerline_length_m;
        g.segments += 1;
        g.opening_deduction_m3 += opening_deduction_m3;
        g.column_overlap_deduction_m3 += w.column_overlap_deduction_m3;
        g.used_default_thickness |= used_default_thickness;
        if let Some(note) = &norm.note {
            push_unique(&mut g.thickness_notes, note);
        }
        push_unique(&mut g.layers, w.layer.trim());
        push_unique(&mut g.sources, w.source_label.trim());
        // 逐段条目洞口扣减同步换算后口径，逐笔公式与组级
        // 合计同源对账
        let mut entry = w.clone();
        entry.opening_deduction_m3 = opening_deduction_m3;
        g.entries.push(entry);
    }

    // beta.5 排除段被传入算量的汇总警告（明示口径）
    {
        let excluded: Vec<&AutoWallInput> = input
            .walls
            .iter()
            .filter(|w| !w.exclusion_reason.trim().is_empty())
            .collect();
        if !excluded.is_empty() {
            warnings.push(format!(
                "有 {} 段带排除原因的墙被传入算量（中心线长合计 {:.2}m，如「{}」），已按材质待核对单独成行、不计入砌体/混凝土工程量，请核对勾选后重算",
                excluded.len(),
                excluded.iter().map(|w| w.centerline_length_m).sum::<f64>(),
                excluded[0].exclusion_reason.trim()
            ));
        }
    }

    // 待补参数 warnings（行备注同步标「待补参数」，默认值可用但不明示不行）
    let storey_needs_param = p.storey_height_needs_parameter();
    if storey_needs_param
        && (!input.walls.is_empty()
            || !input.rooms.is_empty()
            || input.columns.iter().any(|c| c.height_m.is_none()))
    {
        warnings.push(format!(
            "待补参数：层高工程参数缺失，当前按 {}m 计（默认值/字面值），请补层高参数后重算",
            fmt_num(p.storey_height_m)
        ));
    }
    if p.default_wall_thickness_needs_parameter()
        && wall_groups.values().any(|g| g.used_default_thickness)
    {
        warnings.push(format!(
            "待补参数：墙厚工程参数缺失，未给墙厚的墙段当前按默认墙厚 {}m 计，请补墙厚参数后重算",
            fmt_num(p.default_wall_thickness_m)
        ));
    }
    let storey_pending_txt = if storey_needs_param {
        format!(
            "；待补参数：层高参数缺失，当前按{}m计（默认值/字面值），请补层高参数后重算",
            fmt_num(p.storey_height_m)
        )
    } else {
        String::new()
    };

    // 洞口归组：指明挂载墙厚但无该组墙时不串扣其他组（挂载
    // 墙段未被识别/未勾选，串扣会扣错墙厚组体积与抹灰），警告
    // 未扣；同墙厚多材质组时按各组中心线长比例分摊并警告待核对
    // （洞口只给了挂载墙厚、未给材质）；未指明组扣默认墙厚组
    // （优先砌体组），无此组扣中心线最长组（旧口径，多组时提示
    // 人工核对）。
    let mut opening_for_wall: BTreeMap<(WallMaterial, i64), f64> = BTreeMap::new();
    let mut unassigned_opening = 0.0;
    for (key, area) in &opening_by_thickness {
        match key {
            Some(t) => {
                let candidates: Vec<((WallMaterial, i64), f64)> = wall_groups
                    .iter()
                    .filter(|((_, t_mm), _)| t_mm == t)
                    .map(|(k, g)| (*k, g.centerline_m))
                    .collect();
                if candidates.is_empty() {
                    warnings.push(format!(
                        "门窗洞口 {area:.3}m² 挂载墙厚 {t}mm，但无该墙厚墙段，未扣墙体积/抹灰（不串扣其他墙组），请核对墙识别/勾选"
                    ));
                } else if candidates.len() == 1 {
                    *opening_for_wall.entry(candidates[0].0).or_insert(0.0) += area;
                } else {
                    let total_len: f64 = candidates.iter().map(|(_, len)| len).sum();
                    let descs: Vec<String> = candidates
                        .iter()
                        .map(|((m, t_mm), _)| wall_group_desc(*m, *t_mm))
                        .collect();
                    warnings.push(format!(
                        "门窗洞口 {area:.3}m² 挂载墙厚 {t}mm 同时有{}多材质墙组，已按各组中心线长比例分摊扣减，请核对门窗所在墙材质",
                        descs.join("、")
                    ));
                    for (k, len) in &candidates {
                        *opening_for_wall.entry(*k).or_insert(0.0) += area * len / total_len;
                    }
                }
            }
            None => unassigned_opening += area,
        }
    }
    if unassigned_opening > 1e-9 {
        if wall_groups.is_empty() {
            warnings.push(format!(
                "门窗洞口面积 {unassigned_opening:.3}m² 无墙段可扣（未输入墙），仅生成门窗樘数行，请核对墙输入"
            ));
        } else {
            // 默认墙厚同口径归并后找组（默认 270 时扣归并的 250 组），
            // 同厚多材质优先砌体组，其次中心线最长组
            let default_mm = normalize_wall_thickness_mm(mm(p.default_wall_thickness_m)).group_mm;
            let target = if wall_groups.contains_key(&(WallMaterial::Masonry, default_mm)) {
                (WallMaterial::Masonry, default_mm)
            } else {
                *wall_groups
                    .iter()
                    .filter(|((_, t_mm), _)| *t_mm == default_mm)
                    .max_by(|a, b| a.1.centerline_m.total_cmp(&b.1.centerline_m))
                    .map(|(k, _)| k)
                    .unwrap_or_else(|| {
                        wall_groups
                            .iter()
                            .max_by(|a, b| a.1.centerline_m.total_cmp(&b.1.centerline_m))
                            .map(|(k, _)| k)
                            .unwrap()
                    })
            };
            if wall_groups.len() > 1 {
                warnings.push(format!(
                    "未指明所在墙厚的门窗洞口 {unassigned_opening:.3}m² 已扣{}；多墙厚/多材质时请在输入中指明所在墙厚核对",
                    wall_group_desc(target.0, target.1)
                ));
            }
            *opening_for_wall.entry(target).or_insert(0.0) += unassigned_opening;
        }
    }

    // 洞口扣减封顶分摊：每组洞口不得超过本组毛墙面（中心线长×层高），
    // 超额按其他组剩余毛墙面比例分摊；全组毛墙面仍不够时，剩余超额
    // 警告且不扣（量测只记实际扣减量，公式再以 MAX(0,...) 兜底）。
    let mut opening_cap_notes: BTreeMap<(WallMaterial, i64), String> = BTreeMap::new();
    if !wall_groups.is_empty() && opening_for_wall.values().any(|a| *a > 1e-9) {
        let gross_of = |key: &(WallMaterial, i64)| {
            wall_groups
                .get(key)
                .map(|g| g.centerline_m * p.storey_height_m)
                .unwrap_or(0.0)
        };
        let mut excess = 0.0;
        for (key, area) in opening_for_wall.iter_mut() {
            let gross = gross_of(key);
            if *area > gross + 1e-9 {
                let over = *area - gross;
                warnings.push(format!(
                    "{}洞口面积 {area:.3}m² 超过本组毛墙面 {gross:.3}m²，已封顶扣减，超额 {over:.3}m² 分摊其他墙组，请核对中心线长、层高与洞口是否重复",
                    wall_group_desc(key.0, key.1)
                ));
                opening_cap_notes.insert(
                    *key,
                    format!(
                        "本组洞口超过毛墙面{gross:.3}m²已封顶，超额{over:.3}m²分摊其他墙组（待核对）"
                    ),
                );
                excess += over;
                *area = gross;
            }
        }
        if excess > 1e-9 {
            // 其他组剩余毛墙面（封顶后未被洞口占用的部分）
            let remaining: Vec<((WallMaterial, i64), f64)> = wall_groups
                .keys()
                .map(|key| {
                    let used = opening_for_wall.get(key).copied().unwrap_or(0.0);
                    (*key, (gross_of(key) - used).max(0.0))
                })
                .filter(|(_, cap)| *cap > 1e-9)
                .collect();
            let total_cap: f64 = remaining.iter().map(|(_, cap)| cap).sum();
            if total_cap <= 1e-9 {
                warnings.push(format!(
                    "门窗洞口超额 {excess:.3}m² 超过全部墙组毛墙面，未扣减，请核对洞口是否重复或墙输入是否缺失"
                ));
            } else {
                let spill = excess.min(total_cap);
                for (key, cap) in &remaining {
                    let share = spill * cap / total_cap;
                    if share > 1e-9 {
                        *opening_for_wall.entry(*key).or_insert(0.0) += share;
                        opening_cap_notes.entry(*key).or_insert_with(|| {
                            format!("含其他墙组超额分摊洞口{share:.3}m²（待核对）")
                        });
                    }
                }
                if excess > total_cap + 1e-9 {
                    warnings.push(format!(
                        "门窗洞口超额 {:.3}m² 分摊后仍超过全部墙组毛墙面，未扣减，请核对洞口是否重复或墙输入是否缺失",
                        excess - total_cap
                    ));
                }
            }
        }
    }

    // ---------- beta.35 A8 构造柱：先算砌体扣减归组 ----------
    // 柱高缺省 = 砌筑净高（层高-梁高，与砌体同口径）；扣减只扣
    // 砌体组：指明墙厚无该组不串扣，未指明扣最长砌体组并警告
    struct TieGroup {
        code: String,
        count: u32,
        width_m: f64,
        depth_m: f64,
        tooth_m: f64,
        height_m: f64,
        section_confirmed: bool,
        layers: Vec<String>,
        sources: Vec<String>,
    }
    let tie_net_h = p.storey_height_m
        - p.beam_height_m
            .filter(|v| v.is_finite() && *v > 0.0 && *v < p.storey_height_m)
            .unwrap_or(0.0);
    let mut tie_groups: Vec<TieGroup> = Vec::new();
    let mut tie_deduction_for_wall: BTreeMap<(WallMaterial, i64), f64> = BTreeMap::new();
    // E2：构造柱扣减归组的同时记录编号，作为自动扣明细的
    // 具体来源标识（人工扣减来源键 GZ1 可精确比对防双扣）
    let mut tie_codes_for_wall: BTreeMap<(WallMaterial, i64), Vec<String>> = BTreeMap::new();
    for (i, t) in input.tie_columns.iter().enumerate() {
        check_positive(&format!("第{}组构造柱截面宽", i + 1), t.width_m)?;
        check_positive(&format!("第{}组构造柱截面深", i + 1), t.depth_m)?;
        check_non_negative(&format!("第{}组构造柱马牙槎宽", i + 1), t.tooth_width_m)?;
        if t.count == 0 {
            return Err(format!("第{}组构造柱根数为 0", i + 1));
        }
        let h = t.height_m.unwrap_or(tie_net_h);
        check_positive(&format!("第{}组构造柱柱高", i + 1), h)?;
        let code = {
            let c = t.code.trim().to_uppercase();
            if c.is_empty() { "GZ".to_string() } else { c }
        };
        // 砌体扣减归组
        let along_m = t.width_m + t.tooth_width_m;
        let masonry_groups: Vec<i64> = wall_groups
            .keys()
            .filter(|(m, _)| *m == WallMaterial::Masonry)
            .map(|(_, t_mm)| *t_mm)
            .collect();
        if masonry_groups.is_empty() {
            warnings.push(format!(
                "构造柱 {code} {} 根无砌体墙组可扣（未输入/未勾选砌体墙），混凝土照常计量、砌体未扣，请核对",
                t.count
            ));
        } else {
            let target_mm = match t.wall_thickness_m {
                Some(wt) => {
                    check_positive(&format!("第{}组构造柱所在墙厚", i + 1), wt)?;
                    let norm = normalize_wall_thickness_mm(mm(wt));
                    if masonry_groups.contains(&norm.group_mm) {
                        Some(norm.group_mm)
                    } else {
                        warnings.push(format!(
                            "构造柱 {code} 所在墙厚 {}mm 无该墙厚砌体组，砌体未扣（不串扣其他墙组），请核对墙识别/勾选",
                            norm.group_mm
                        ));
                        None
                    }
                }
                None => {
                    let best = masonry_groups
                        .iter()
                        .max_by(|a, b| {
                            wall_groups[&(WallMaterial::Masonry, **a)]
                                .centerline_m
                                .total_cmp(&wall_groups[&(WallMaterial::Masonry, **b)].centerline_m)
                        })
                        .copied();
                    if masonry_groups.len() > 1 {
                        warnings.push(format!(
                            "构造柱 {code} 未指明所在墙厚，砌体扣减已扣中心线最长砌体组（{}厚），多墙厚时请核对",
                            best.unwrap_or(0)
                        ));
                    }
                    best
                }
            };
            if let Some(t_mm) = target_mm {
                let wall_t = t_mm as f64 / 1000.0;
                let deduct = along_m * t.depth_m.min(wall_t) * h * t.count as f64;
                *tie_deduction_for_wall
                    .entry((WallMaterial::Masonry, t_mm))
                    .or_insert(0.0) += deduct;
                push_unique(
                    tie_codes_for_wall
                        .entry((WallMaterial::Masonry, t_mm))
                        .or_default(),
                    &code,
                );
                out.tie_column_masonry_deduction_m3 += deduct;
            }
        }
        out.tie_column_count += t.count;
        out.tie_column_volume_m3 += t.section_area_each_m2() * h * t.count as f64;
        if !t.section_confirmed {
            warnings.push(format!(
                "构造柱 {code} {} 根截面/柱高为占位推定（{}×{}含马牙槎{}、柱高{}m），请在生成预览填写截面与柱高后重算",
                t.count,
                mm(t.width_m),
                mm(t.depth_m),
                mm(t.tooth_width_m),
                fmt_num(h)
            ));
        }
        // 同编号同规格合并一行
        if let Some(g) = tie_groups.iter_mut().find(|g: &&mut TieGroup| {
            g.code == code
                && mm(g.width_m) == mm(t.width_m)
                && mm(g.depth_m) == mm(t.depth_m)
                && mm(g.tooth_m) == mm(t.tooth_width_m)
                && mm(g.height_m) == mm(h)
        }) {
            g.count += t.count;
            g.section_confirmed &= t.section_confirmed;
            push_unique(&mut g.layers, t.layer.trim());
            push_unique(&mut g.sources, t.source_label.trim());
        } else {
            let mut g = TieGroup {
                code,
                count: t.count,
                width_m: t.width_m,
                depth_m: t.depth_m,
                tooth_m: t.tooth_width_m,
                height_m: h,
                section_confirmed: t.section_confirmed,
                layers: Vec::new(),
                sources: Vec::new(),
            };
            push_unique(&mut g.layers, t.layer.trim());
            push_unique(&mut g.sources, t.source_label.trim());
            tie_groups.push(g);
        }
    }

    // 墙按材质分部生成：砌体工程 / 混凝土墙工程 / 墙工程（材质
    // 待核对），混凝土与未知材质不进砌体分部（beta.29 A3）。
    // 抹灰行先收集、材质循环后统一进独立「墙体抹灰工程」分部
    // （beta.31 C3），不混入任一墙体分部小计
    let mut plaster_body: Vec<CalcRow> = Vec::new();
    // beta.6 待指认合计（Hardy 评审 2）：默认勾选进总计，
    // 生成警告明示 X 段 Y m³（组口径净体积）
    let mut unknown_segments = 0usize;
    let mut unknown_volume_m3 = 0.0f64;
    let mut last_section: Option<&'static str> = None;
    for material in [
        WallMaterial::Masonry,
        WallMaterial::ShearWall,
        WallMaterial::Concrete,
        WallMaterial::Unknown,
    ] {
        let material_groups: Vec<(&(WallMaterial, i64), &WallGroup)> = wall_groups
            .iter()
            .filter(|((m, _), _)| *m == material)
            .collect();
        if material_groups.is_empty() {
            continue;
        }
        // 剪力墙与混凝土墙同属混凝土墙工程分部，只出一个分组行
        if last_section != Some(material.section_name()) {
            body.push(group_row(
                1,
                Specialty::Civil,
                material.section_name(),
                &mark_prefix,
                &floor,
            ));
            last_section = Some(material.section_name());
        }
        for ((_, t_mm), g) in material_groups {
            let thickness_m = *t_mm as f64 / 1000.0;
            // 材质限定词：砌体为空（旧行名/标签格式不变），
            // 混凝土/未知带限定防与砌体同厚组串行串量测
            let mat_qual = wall_material_qualifier(material);
            let wall_desc = wall_group_desc(material, *t_mm);
            if material == WallMaterial::Unknown {
                warnings.push(format!(
                    "{wall_desc}材质未知，已单独生成「墙体积（材质待核对）」行、不计入砌体/混凝土工程量，请核对墙材质后重算"
                ));
            }
            let len_meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Length,
                g.centerline_m,
                "m",
                format!("{meas_prefix} / 墙中心线长（{mat_qual}{t_mm}厚）"),
            );
            let opening_area = opening_for_wall
                .get(&(material, *t_mm))
                .copied()
                .unwrap_or(0.0);
            let opening_meas = if opening_area > 1e-9 {
                Some(meas_alloc.upsert(
                    "",
                    MeasureKind::Area,
                    opening_area,
                    "m²",
                    format!(
                        "{meas_prefix} / 门窗洞口面积（{mat_qual}{t_mm}厚墙，仅供墙体扣减，不作结算）"
                    ),
                ))
            } else {
                None
            };
            let gross_area = g.centerline_m * p.storey_height_m;
            // beta.33 A3 砌筑净高 = 层高 - 梁高（仅砌体；梁高未给
            // 时净高=层高旧口径）。体积毛面积按净高，抹灰/洞口封顶
            // 仍按层高墙面口径。
            let beam_h = if material == WallMaterial::Masonry {
                p.beam_height_m
                    .filter(|v| v.is_finite() && *v > 0.0 && *v < p.storey_height_m)
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            let net_height_m = p.storey_height_m - beam_h;
            let vol_gross_area = g.centerline_m * net_height_m;
            // 封顶分摊后洞口至多等于毛墙面；恰达毛墙面且非封顶所致时提示
            if opening_area >= gross_area - 1e-9
                && opening_area > 0.0
                && !opening_cap_notes.contains_key(&(material, *t_mm))
            {
                warnings.push(format!(
                    "{wall_desc}洞口面积 {opening_area:.3}m² 已达到毛墙面 {gross_area:.3}m²，净墙面为零，请核对中心线长、层高与洞口是否重复"
                ));
            }
            let thickness_expr = if *t_mm == mm(p.default_wall_thickness_m) {
                expr_or_literal(&p.default_wall_thickness_expr, thickness_m)
            } else {
                fmt_num(thickness_m)
            };
            let opening_deduction = g.opening_deduction_m3;
            let column_deduction = g.column_overlap_deduction_m3;
            // beta.35 A8 构造柱与砌体重叠扣减（仅砌体组有值）
            let tie_deduction = tie_deduction_for_wall
                .get(&(material, *t_mm))
                .copied()
                .unwrap_or(0.0);
            // 体积：给了已算好的洞口扣减体积就直接扣它，不再扣洞口
            // 面积×墙厚（防双扣）；柱重叠扣减在此之后明示扣减
            let raw_volume = if opening_deduction > 1e-9 {
                vol_gross_area * thickness_m - opening_deduction - column_deduction - tie_deduction
            } else {
                (vol_gross_area - opening_area) * thickness_m - column_deduction - tie_deduction
            };
            // 预览与公式同口径下限 0（MAX(0,...)），超额扣减不产生负量
            let volume = raw_volume.max(0.0);
            out.wall_volume_m3 += volume;
            if material == WallMaterial::Unknown {
                unknown_segments += g.segments;
                unknown_volume_m3 += volume;
            }
            if raw_volume <= 0.0 && (opening_deduction > 0.0 || column_deduction > 0.0) {
                warnings.push(format!(
                    "{wall_desc}扣减后体积 {raw_volume:.3}m³ 为负或零，已按 MAX(0,...) 下限 0 计、超额部分未扣（洞口扣减 {opening_deduction:.3}m³、柱重叠扣减 {column_deduction:.3}m³），请核对扣减是否重复或超量"
                ));
            }
            if opening_deduction > 1e-9 && opening_area > 1e-9 {
                let expected = opening_area * thickness_m;
                // E4：组级差异阈值收紧到舍入级（原 0.05m³/10%
                // 会掩盖真差异，如一樘窗未落段约差 0.1m³ 量级
                // 以下的小洞口差异），超舍入级即警告待核对。
                if (opening_deduction - expected).abs() > GROUP_DIFF_ROUNDING_TOL_M3 {
                    warnings.push(format!(
                        "{wall_desc}已算洞口扣减体积 {opening_deduction:.4}m³ 与洞口面积×墙厚 {expected:.4}m³ 差 {:+.4}m³（超舍入级 {:.4}m³），体积已按已算扣减计（不双扣），逐段洞口扣减完整性待核对，请核对扣减来源/是否有洞口未落段",
                        opening_deduction - expected,
                        GROUP_DIFF_ROUNDING_TOL_M3
                    ));
                }
            }
            // A3 公式明示净高：砌体 (层高-梁高)，其余层高
            let vol_height_expr = if beam_h > 0.0 {
                let beam_expr = expr_or_literal(&p.beam_height_expr, beam_h);
                format!("({storey_expr}[层高]-{beam_expr}[梁高])")
            } else {
                format!("{storey_expr}[层高]")
            };
            let vol_net_expr = match &opening_meas {
                Some(om) => format!(
                    "({}[墙中心线长:{mat_qual}{t_mm}厚]*{vol_height_expr}-{}[扣门窗洞口])",
                    len_meas.id, om.id
                ),
                None => format!(
                    "{}[墙中心线长:{mat_qual}{t_mm}厚]*{vol_height_expr}",
                    len_meas.id
                ),
            };
            let mut volume_formula = if opening_deduction > 1e-9 {
                format!(
                    "{}[墙中心线长:{mat_qual}{t_mm}厚]*{vol_height_expr}*{thickness_expr}[墙厚{t_mm}]-{}[扣门窗洞口体积]",
                    len_meas.id,
                    fmt_deduction(opening_deduction)
                )
            } else {
                format!("{vol_net_expr}*{thickness_expr}[墙厚{t_mm}]")
            };
            if column_deduction > 1e-9 {
                volume_formula.push_str(&format!(
                    "-{}[扣柱重叠体积]",
                    fmt_deduction(column_deduction)
                ));
            }
            if tie_deduction > 1e-9 {
                volume_formula
                    .push_str(&format!("-{}[扣构造柱体积]", fmt_deduction(tie_deduction)));
            }
            // 体积下限 0：参数改小/扣减超量时公式不产生负工程量
            let volume_formula = format!("MAX(0,{volume_formula})");
            let src = source_text(&g.layers, &g.sources);
            let deduct_txt = if opening_deduction > 1e-9 {
                format!(
                    "已扣门窗洞口体积 {opening_deduction:.4}m³（上游已算好，公式明示扣减；洞口面积 {opening_area:.3}m² 不在体积公式重复扣、仅供抹灰扣减，门窗按樘结算）"
                )
            } else if opening_meas.is_some() {
                format!(
                    "已扣门窗洞口 {opening_area:.3}m²（按规格宽×高×樘数，洞口量测仅供扣减，门窗按樘结算）"
                )
            } else {
                "无门窗洞口可扣（未输入门窗或洞口为零，请核对）".to_string()
            };
            let tie_txt = if tie_deduction > 1e-9 {
                format!(
                    "；已扣构造柱与砌体重叠体积 {tie_deduction:.4}m³（公式明示扣减，构造柱混凝土另行计量不重复）"
                )
            } else {
                String::new()
            };
            let column_txt = if column_deduction > 1e-9 {
                format!(
                    "；已扣墙柱重叠体积 {column_deduction:.4}m³（公式明示扣减，墙柱重叠不重复计量）"
                )
            } else {
                String::new()
            };
            let thickness_pending_txt =
                if g.used_default_thickness && p.default_wall_thickness_needs_parameter() {
                    format!(
                        "；待补参数：墙厚参数缺失，当前按默认墙厚{}m计，请补墙厚参数后重算",
                        fmt_num(p.default_wall_thickness_m)
                    )
                } else {
                    String::new()
                };
            let pending_txt = format!("{storey_pending_txt}{thickness_pending_txt}");
            // 待核对说明：墙厚归并/保留原厚 + 洞口封顶分摊，进备注与特征
            let mut review_parts: Vec<String> = g.thickness_notes.clone();
            if let Some(cap_note) = opening_cap_notes.get(&(material, *t_mm)) {
                review_parts.push(cap_note.clone());
            }
            let review_txt = if review_parts.is_empty() {
                String::new()
            } else {
                format!("；{}", review_parts.join("；"))
            };
            let (volume_row_name, material_txt) = match material {
                WallMaterial::Masonry => (format!("{t_mm}厚 砌体墙"), String::new()),
                WallMaterial::ShearWall => (
                    format!("{t_mm}厚 混凝土剪力墙"),
                    "；混凝土剪力墙按体积 m³ 结算，不计入砌体工程量".to_string(),
                ),
                WallMaterial::Concrete => (
                    format!("{t_mm}厚 混凝土墙"),
                    "；混凝土墙按体积 m³ 结算，不计入砌体工程量".to_string(),
                ),
                WallMaterial::Unknown => (
                    format!("{t_mm}厚 墙（材质待核对）"),
                    "；材质待核对：未计入砌体/混凝土工程量，请核对墙材质后重算".to_string(),
                ),
            };
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                volume_row_name.clone(),
                volume_formula,
                "m³",
                format!(
                    "{mark_prefix}；{wall_desc} {} 段，中心线长合计 {:.3}m{src}；公式 MAX(0,（中心线长×{}-洞口）×墙厚) 按 m³ 结算{material_txt}；{deduct_txt}{column_txt}{tie_txt}{pending_txt}{review_txt}",
                    g.segments,
                    g.centerline_m,
                    if beam_h > 0.0 {
                        format!(
                            "砌筑净高（层高{}-梁高{}={}m）",
                            fmt_num(p.storey_height_m),
                            fmt_num(beam_h),
                            fmt_num(net_height_m)
                        )
                    } else {
                        "层高".to_string()
                    }
                ),
                &len_meas,
            );
            row.floor = floor.clone();
            row.item_feature = match material {
                WallMaterial::Masonry => {
                    format!("{t_mm}厚墙按体积 m³ 结算，扣门窗洞口")
                }
                WallMaterial::ShearWall => {
                    format!("混凝土剪力墙{t_mm}厚按体积 m³ 结算，扣门窗洞口；非砌体")
                }
                WallMaterial::Concrete => {
                    format!("混凝土墙{t_mm}厚按体积 m³ 结算，扣门窗洞口；非砌体")
                }
                WallMaterial::Unknown => {
                    format!("{t_mm}厚墙材质待核对，按体积 m³ 暂计，扣门窗洞口")
                }
            };
            if column_deduction > 1e-9 {
                row.item_feature.push_str("、扣墙柱重叠");
            }
            if tie_deduction > 1e-9 {
                row.item_feature.push_str("、扣构造柱");
            }
            if !pending_txt.is_empty() {
                row.item_feature.push_str("；待补参数（见备注）");
            }
            if !review_txt.is_empty() {
                row.item_feature.push_str("；墙厚/洞口待核对（见备注）");
            }
            // ---------- v1.3.0 逐笔行模式 ----------
            // 本组任一段带 segment_id 时：L2 组小计行 + L3 一段一行
            // （无段 ID 的余段合并一行「无段ID汇总」），公式
            // 长×(逐段高度或净高)×厚−本段洞口−本段柱重叠−构造柱
            // 分摊−人工扣减，自动/人工扣减分开记账明示。无段 ID
            // 时 segment_rows 为 None，保持原分组单行（金标不变）。
            let segment_rows: Option<(CalcRow, Vec<CalcRow>, f64)> = if g
                .entries
                .iter()
                .any(|e| !e.segment_id.trim().is_empty())
            {
                let lengths: Vec<f64> = g.entries.iter().map(|e| e.centerline_length_m).collect();
                // 洞口扣减：逐段已给（组和>0）用逐段值；只给组级
                // 洞口面积时按段长比例分摊体积并警告（不全压首段）
                let opening_apportioned = opening_deduction <= 1e-9 && opening_area > 1e-9;
                let opening_shares: Vec<f64> = if opening_apportioned {
                    warnings.push(format!(
                            "{wall_desc}逐笔行洞口扣减未逐段给出，组级洞口面积 {opening_area:.3}m²×墙厚已按段长比例分摊到各段，请核对洞口实际所在段后逐段填写"
                        ));
                    apportion_deduction_by_length(opening_area * thickness_m, &lengths)
                } else {
                    g.entries.iter().map(|e| e.opening_deduction_m3).collect()
                };
                // 构造柱扣减只有组级总量：按段长比例分摊
                let tie_shares = apportion_deduction_by_length(tie_deduction, &lengths);
                // E4 逐段洞口完整性：逐段和与组级洞口面积×墙厚
                // 在舍入级内对账一致才算完整；逐段和偏小=有洞口
                // 未落段（未完整），偏大=疑重复/口径不一致。
                let opening_expected_m3 = opening_area * thickness_m;
                let opening_group_status = if opening_apportioned {
                    OpeningDeductionCompleteness::Apportioned
                } else if opening_area > 1e-9 {
                    let diff = opening_deduction - opening_expected_m3;
                    if diff.abs() <= GROUP_DIFF_ROUNDING_TOL_M3 {
                        OpeningDeductionCompleteness::Complete
                    } else if diff < 0.0 {
                        OpeningDeductionCompleteness::Incomplete
                    } else {
                        OpeningDeductionCompleteness::Mismatch
                    }
                } else if opening_deduction > 1e-9 {
                    // 只有逐段扣减、无组级洞口量可对账
                    OpeningDeductionCompleteness::Unknown
                } else {
                    OpeningDeductionCompleteness::Unknown
                };
                let opening_evidence = opening_area > 1e-9 || opening_deduction > 1e-9;
                let tie_codes: Vec<String> = tie_codes_for_wall
                    .get(&(material, *t_mm))
                    .cloned()
                    .unwrap_or_default();
                // 段 ID 重复检测（量测标签以 #n 区分，防 upsert 串段）
                let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
                for e in &g.entries {
                    let id = e.segment_id.trim();
                    if !id.is_empty() {
                        *id_counts.entry(id.to_string()).or_insert(0) += 1;
                    }
                }
                for (id, count) in &id_counts {
                    if *count > 1 {
                        warnings.push(format!(
                                "{wall_desc}段 ID {id} 重复 {count} 次，逐笔行量测已以 #n 区分，请核对段 ID 唯一性"
                            ));
                    }
                }
                let mut id_seen: BTreeMap<String, usize> = BTreeMap::new();
                let mut rows: Vec<CalcRow> = Vec::new();
                let mut total = 0.0;
                let mut any_clamped = false;
                let mut unconfirmed_ids: Vec<String> = Vec::new();
                let mut anomaly_ids: Vec<String> = Vec::new();
                let mut opening_incomplete_ids: Vec<String> = Vec::new();
                let mut rest_column_apportioned = false;
                // 无段 ID 余段汇总（fallback 长等）：长/扣减分别合计，
                // 高度逐段不同时毛量按 Σ长×高 字面量明示
                let mut rest_len = 0.0;
                let mut rest_gross_terms: Vec<String> = Vec::new();
                let mut rest_opening = 0.0;
                let mut rest_column = 0.0;
                let mut rest_tie = 0.0;
                let mut rest_manual = 0.0;
                let mut rest_manual_notes: Vec<String> = Vec::new();
                let mut rest_count = 0usize;
                for (idx, e) in g.entries.iter().enumerate() {
                    let seg_opening = opening_shares[idx];
                    let seg_tie = tie_shares[idx];
                    let height_m = e.height_m.unwrap_or(net_height_m);
                    let id = e.segment_id.trim().to_string();
                    if id.is_empty() {
                        rest_count += 1;
                        rest_len += e.centerline_length_m;
                        rest_gross_terms.push(format!(
                            "{}*{}",
                            fmt_deduction(e.centerline_length_m),
                            fmt_deduction(height_m)
                        ));
                        rest_opening += seg_opening;
                        rest_column += e.column_overlap_deduction_m3;
                        rest_column_apportioned |=
                            e.column_overlap_apportioned && e.column_overlap_deduction_m3 > 1e-9;
                        rest_tie += seg_tie;
                        rest_manual += e.manual_deduction_m3;
                        if e.manual_deduction_m3 > 1e-9 {
                            if e.manual_deduction_note.trim().is_empty() {
                                warnings.push(format!(
                                    "{wall_desc}无段ID墙人工扣减 {:.4}m³ 无说明，请补扣减理由",
                                    e.manual_deduction_m3
                                ));
                            } else {
                                push_unique(&mut rest_manual_notes, e.manual_deduction_note.trim());
                            }
                        }
                        continue;
                    }
                    let nth = {
                        let n = id_seen.entry(id.clone()).or_insert(0);
                        *n += 1;
                        *n
                    };
                    let id_tag = if id_counts.get(&id).copied().unwrap_or(0) > 1 {
                        format!("{id}#{nth}")
                    } else {
                        id.clone()
                    };
                    let seg_meas = meas_alloc.upsert(
                        e.layer.trim(),
                        MeasureKind::Length,
                        e.centerline_length_m,
                        "m",
                        format!("{meas_prefix} / 墙段{id_tag}中心线长（{mat_qual}{t_mm}厚）"),
                    );
                    let (height_expr, height_txt) = match e.height_m {
                        Some(h) => (
                            format!("{}[逐段墙高]", fmt_deduction(h)),
                            format!("逐段墙高 {}m（调用方给定，不再扣梁高）", fmt_num(h)),
                        ),
                        None => (
                            vol_height_expr.clone(),
                            if beam_h > 0.0 {
                                format!(
                                    "砌筑净高 {}m（层高{}-梁高{}）",
                                    fmt_num(net_height_m),
                                    fmt_num(p.storey_height_m),
                                    fmt_num(beam_h)
                                )
                            } else {
                                format!("层高 {}m", fmt_num(p.storey_height_m))
                            },
                        ),
                    };
                    let auto_deduction = seg_opening + e.column_overlap_deduction_m3 + seg_tie;
                    let raw = e.centerline_length_m * height_m * thickness_m
                        - auto_deduction
                        - e.manual_deduction_m3;
                    let seg_volume = raw.max(0.0);
                    if raw < -1e-9 {
                        any_clamped = true;
                        warnings.push(format!(
                                "墙段{id}扣减后体积 {raw:.4}m³ 为负，已按 MAX(0,...) 下限 0 计、超额部分未扣（自动扣减 {auto_deduction:.4}m³、人工扣减 {:.4}m³），请核对本段扣减是否重复或超量",
                                e.manual_deduction_m3
                            ));
                    }
                    total += seg_volume;
                    if !e.confirmed {
                        unconfirmed_ids.push(id.clone());
                    }
                    if e.segment_flags.iter().any(|f| {
                        matches!(
                            f.trim(),
                            "碎段" | "洞口宽超段长" | "自由端" | "来源不明" | "回填待核对"
                        )
                    }) {
                        anomaly_ids.push(id.clone());
                    }
                    if e.manual_deduction_m3 > 1e-9 && e.manual_deduction_note.trim().is_empty() {
                        warnings.push(format!(
                            "墙段{id}人工扣减 {:.4}m³ 无说明，请补扣减理由",
                            e.manual_deduction_m3
                        ));
                    }
                    // E2 本段已自动扣明细（洞口/柱重叠/构造柱，
                    // 分摊标记+来源键），供 UI 列出防双扣并随段
                    // 记录落盘；E3 分摊量在此统一标记。
                    let mut auto_details: Vec<AutoDeductionDetail> = Vec::new();
                    if seg_opening > 1e-9 {
                        let mut d = AutoDeductionDetail::new(
                            AutoDeductionKind::Opening,
                            seg_opening,
                            opening_apportioned,
                            if opening_apportioned {
                                format!("opening:group:{t_mm}")
                            } else {
                                format!("opening:{id}")
                            },
                        );
                        d.source_keys = e.opening_source_keys.clone();
                        auto_details.push(d);
                    }
                    if e.column_overlap_deduction_m3 > 1e-9 {
                        auto_details.push(AutoDeductionDetail::new(
                            AutoDeductionKind::ColumnOverlap,
                            e.column_overlap_deduction_m3,
                            e.column_overlap_apportioned,
                            if e.column_overlap_apportioned {
                                format!("column-overlap:group:{t_mm}")
                            } else {
                                format!("column-overlap:{id}")
                            },
                        ));
                    }
                    if seg_tie > 1e-9 {
                        let mut d = AutoDeductionDetail::new(
                            AutoDeductionKind::TieColumn,
                            seg_tie,
                            true,
                            format!("tie-column:group:{t_mm}"),
                        );
                        d.source_keys = tie_codes.clone();
                        auto_details.push(d);
                    }
                    // E4 本段洞口完整性：显式声明优先，其次组级对账
                    let opening_status = match e.opening_deduction_complete {
                        Some(true) => OpeningDeductionCompleteness::Complete,
                        Some(false) => OpeningDeductionCompleteness::Incomplete,
                        None => opening_group_status,
                    };
                    let opening_needs_review = opening_status.needs_review()
                        && (opening_evidence || e.opening_deduction_complete == Some(false));
                    if opening_needs_review
                        && opening_status != OpeningDeductionCompleteness::Apportioned
                    {
                        opening_incomplete_ids.push(id.clone());
                    }
                    // E2 人工扣减与自动扣减重合判定（防双扣）
                    let manual_overlap = check_manual_deduction_overlap(
                        e.manual_deduction_kind,
                        &e.manual_deduction_source_key,
                        e.manual_deduction_m3,
                        &auto_details,
                    );
                    if manual_overlap.is_overlap() {
                        warnings.push(format!(
                            "墙段{id}待核对：{}（人工扣减 {:.4}m³ 类型{}仍计入公式，未静默删除，请核对后改类型/来源键或清除）",
                            manual_overlap.message,
                            e.manual_deduction_m3,
                            e.manual_deduction_kind.label()
                        ));
                    }
                    out.segment_deductions.push(SegmentDeductionDetail {
                        segment_id: id.clone(),
                        auto_deductions: auto_details.clone(),
                        opening_completeness: opening_status,
                        manual_deduction_m3: e.manual_deduction_m3,
                        manual_deduction_kind: e.manual_deduction_kind,
                        manual_deduction_source_key: e.manual_deduction_source_key.clone(),
                        manual_overlap: manual_overlap.clone(),
                    });
                    let mut formula = format!(
                        "{}[墙段{id}中心线长]*{height_expr}*{thickness_expr}[墙厚{t_mm}]",
                        seg_meas.id
                    );
                    if seg_opening > 1e-9 {
                        formula.push_str(&format!(
                            "-{}[{}]",
                            fmt_deduction(seg_opening),
                            if opening_apportioned {
                                "扣门窗洞口体积·按段长分摊"
                            } else {
                                "扣本段门窗洞口体积"
                            }
                        ));
                    }
                    if e.column_overlap_deduction_m3 > 1e-9 {
                        // E3：组级分摊的柱重叠统一标「分摊」，不得
                        // 冒充本段实测（旧公式恒标本段是评审点）
                        formula.push_str(&format!(
                            "-{}[{}]",
                            fmt_deduction(e.column_overlap_deduction_m3),
                            if e.column_overlap_apportioned {
                                "扣柱重叠体积·按段长分摊"
                            } else {
                                "扣本段柱重叠体积"
                            }
                        ));
                    }
                    if seg_tie > 1e-9 {
                        formula.push_str(&format!(
                            "-{}[扣构造柱体积·按段长分摊]",
                            fmt_deduction(seg_tie)
                        ));
                    }
                    if e.manual_deduction_m3 > 1e-9 {
                        formula.push_str(&format!(
                            "-{}[人工扣减]",
                            fmt_deduction(e.manual_deduction_m3)
                        ));
                    }
                    let formula = format!("MAX(0,{formula})");
                    let coords_txt = match (e.segment_a, e.segment_b) {
                        (Some(a), Some(b)) => format!(
                            "，端点 ({:.1},{:.1})→({:.1},{:.1})（图纸坐标）",
                            a.0, a.1, b.0, b.1
                        ),
                        _ => String::new(),
                    };
                    let flags_txt = if e.segment_flags.is_empty() {
                        String::new()
                    } else {
                        format!("；段标记[{}]", e.segment_flags.join("/"))
                    };
                    let confirmed_txt = if e.confirmed {
                        "；本段已人工确认"
                    } else {
                        "；待核对：本段未确认"
                    };
                    let manual_thick_txt = match e.manual_thickness_m {
                        Some(mt) => format!(
                            "；人工改墙厚{}mm（图示厚{}mm，洞口扣减已按新旧厚比例换算，重新生成保留）",
                            (mt * 1000.0).round() as i64,
                            (e.thickness_m.unwrap_or(mt) * 1000.0).round() as i64
                        ),
                        None => String::new(),
                    };
                    let manual_txt = if e.manual_deduction_m3 > 1e-9 {
                        format!(
                            "；人工扣减 {:.4}m³（类型{}、来源键{}，与自动扣减分开记账，公式明示[人工扣减]{}{}）",
                            e.manual_deduction_m3,
                            e.manual_deduction_kind.label(),
                            if e.manual_deduction_source_key.trim().is_empty() {
                                "未填".to_string()
                            } else {
                                e.manual_deduction_source_key.trim().to_string()
                            },
                            if e.manual_deduction_note.trim().is_empty() {
                                "，无说明待补".to_string()
                            } else {
                                format!("，说明：{}", e.manual_deduction_note.trim())
                            },
                            if manual_overlap.is_overlap() {
                                format!("；待核对：{}", manual_overlap.message)
                            } else {
                                String::new()
                            }
                        )
                    } else {
                        String::new()
                    };
                    // E3 自动扣明细备注统一标分摊/本段
                    let auto_detail_txt = if auto_details.is_empty() {
                        "无自动扣减".to_string()
                    } else {
                        auto_details
                            .iter()
                            .map(|d| d.display_text())
                            .collect::<Vec<_>>()
                            .join("、")
                    };
                    let opening_status_txt =
                        if opening_evidence || e.opening_deduction_complete.is_some() {
                            format!(
                                "；{}{}",
                                opening_status.label(),
                                if opening_needs_review {
                                    "，待核对"
                                } else {
                                    ""
                                }
                            )
                        } else {
                            String::new()
                        };
                    let src_txt = source_text(
                        &if e.layer.trim().is_empty() {
                            Vec::new()
                        } else {
                            vec![e.layer.trim().to_string()]
                        },
                        &if e.source_label.trim().is_empty() {
                            Vec::new()
                        } else {
                            vec![e.source_label.trim().to_string()]
                        },
                    );
                    let basis_txt = if e.material_basis.trim().is_empty() {
                        String::new()
                    } else {
                        format!(
                            "；材质判定：{}（依据：{}）",
                            material.label(),
                            e.material_basis.trim()
                        )
                    };
                    let exclusion_txt = if e.exclusion_reason.trim().is_empty() {
                        String::new()
                    } else {
                        format!("；排除原因：{}（已按待核对计）", e.exclusion_reason.trim())
                    };
                    let mut seg_row = CalcRow::item_from_measurement(
                        3,
                        Specialty::Civil,
                        format!("{id} {volume_row_name} 长{:.2}m", e.centerline_length_m),
                        formula,
                        "m³",
                        format!(
                            "{mark_prefix}；墙段{id}逐笔行，来源绑定段ID {id}{coords_txt}{src_txt}；中心线长 {:.3}m、{height_txt}、墙厚{t_mm}mm，公式 MAX(0,长×高×厚-洞口扣减-柱重叠扣减-构造柱分摊-人工扣减) 按 m³ 结算{material_txt}{basis_txt}{exclusion_txt}；自动扣减合计 {auto_deduction:.4}m³（{auto_detail_txt}）{opening_status_txt}{manual_txt}{manual_thick_txt}{flags_txt}{confirmed_txt}{pending_txt}{review_txt}",
                            e.centerline_length_m
                        ),
                        &seg_meas,
                    );
                    seg_row.floor = floor.clone();
                    seg_row.source_label = Some(format!("墙段{id}{coords_txt}"));
                    seg_row.item_feature =
                        format!("{t_mm}厚墙逐段按体积 m³ 结算，段{id}，扣本段洞口/柱重叠");
                    if e.manual_deduction_m3 > 1e-9 {
                        seg_row.item_feature.push_str("、人工扣减单列");
                    }
                    if !e.segment_flags.is_empty() {
                        seg_row
                            .item_feature
                            .push_str(&format!("；段标记{}", e.segment_flags.join("/")));
                    }
                    if !e.confirmed {
                        seg_row.item_feature.push_str("；本段未确认待核对");
                    }
                    if auto_details.iter().any(|d| d.apportioned) {
                        seg_row.item_feature.push_str("；含分摊扣减（见备注）");
                    }
                    if opening_needs_review {
                        seg_row
                            .item_feature
                            .push_str(&format!("；{}待核对", opening_status.label()));
                    }
                    if manual_overlap.is_overlap() {
                        seg_row
                            .item_feature
                            .push_str("；人工扣减疑与自动扣减双扣待核对");
                    }
                    if !pending_txt.is_empty() {
                        seg_row.item_feature.push_str("；待补参数（见备注）");
                    }
                    // E2/E4/E5 段记录由 core 直接落盘（端点/人工
                    // 状态含类型来源键/自动扣明细/洞口完整性/
                    // 拆分来源），app 不必再按段 ID 猜填；已确认
                    // 且无待核对项才绿灯已核对。
                    let default_height_expr = vol_height_expr.clone();
                    seg_row.seg = Some(WallSegmentRecord {
                        id: id.clone(),
                        a: e.segment_a,
                        b: e.segment_b,
                        drawing_id: drawing_id.clone(),
                        scope_tag: scope_tag.clone(),
                        scope_name: String::new(),
                        layer: e.layer.clone(),
                        length_m: e.centerline_length_m,
                        thickness_m: e.thickness_m.unwrap_or(thickness_m),
                        manual_thickness_m: e.manual_thickness_m,
                        height_m: e.height_m,
                        default_height_expr,
                        flags: e.segment_flags.clone(),
                        confirmed: e.confirmed,
                        manual_deduction_m3: e.manual_deduction_m3,
                        manual_deduction_note: e.manual_deduction_note.clone(),
                        manual_deduction_kind: e.manual_deduction_kind,
                        manual_deduction_source_key: e.manual_deduction_source_key.clone(),
                        auto_deductions: auto_details.clone(),
                        opening_deduction_completeness: opening_status,
                        split_parent: e.split_parent.clone(),
                        rule_version: WALL_SEGMENT_RULE_VERSION.to_string(),
                        param_snapshot: segment_param_snapshot(p, beam_h),
                        // 时间戳由 app 编辑/确认时打戳，core 生成留空
                        updated_at: String::new(),
                        verified_at: String::new(),
                        material_label: material.label().to_string(),
                        material_basis: e.material_basis.clone(),
                        exclusion_reason: e.exclusion_reason.clone(),
                    });
                    let seg_pending = !e.confirmed
                        || opening_needs_review
                        || manual_overlap.is_overlap()
                        || e.segment_flags.iter().any(|f| {
                            matches!(
                                f.trim(),
                                "碎段" | "洞口宽超段长" | "自由端" | "来源不明" | "回填待核对"
                            )
                        });
                    seg_row.review_status = if e.confirmed && !seg_pending {
                        ReviewStatus::Verified
                    } else {
                        ReviewStatus::Pending
                    };
                    rows.push(seg_row);
                }
                if rest_count > 0 {
                    let rest_meas = meas_alloc.upsert(
                        first_layer(&g.layers),
                        MeasureKind::Length,
                        rest_len,
                        "m",
                        format!("{meas_prefix} / 墙中心线长（{mat_qual}{t_mm}厚·无段ID）"),
                    );
                    let rest_auto = rest_opening + rest_column + rest_tie;
                    // 毛量：各余段长×高之和（高度可逐段不同）×墙厚；
                    // 公式字面量明示每段长×高，量测只作长合计追溯
                    let rest_gross_area: f64 = g
                        .entries
                        .iter()
                        .filter(|e| e.segment_id.trim().is_empty())
                        .map(|e| e.centerline_length_m * e.height_m.unwrap_or(net_height_m))
                        .sum();
                    let raw = rest_gross_area * thickness_m - rest_auto - rest_manual;
                    let rest_volume = raw.max(0.0);
                    if raw < -1e-9 {
                        any_clamped = true;
                        warnings.push(format!(
                                "{wall_desc}无段ID汇总扣减后体积 {raw:.4}m³ 为负，已按 MAX(0,...) 下限 0 计，请核对扣减"
                            ));
                    }
                    total += rest_volume;
                    let mut formula = format!(
                        "({})[无段ID墙长×高]*{thickness_expr}[墙厚{t_mm}]",
                        rest_gross_terms.join("+")
                    );
                    if rest_opening > 1e-9 {
                        // E3：无段ID汇总的组级洞口分摊同样标分摊
                        formula.push_str(&format!(
                            "-{}[{}]",
                            fmt_deduction(rest_opening),
                            if opening_apportioned {
                                "扣门窗洞口体积·按段长分摊"
                            } else {
                                "扣门窗洞口体积"
                            }
                        ));
                    }
                    if rest_column > 1e-9 {
                        formula.push_str(&format!(
                            "-{}[{}]",
                            fmt_deduction(rest_column),
                            if rest_column_apportioned {
                                "扣柱重叠体积·按段长分摊"
                            } else {
                                "扣柱重叠体积"
                            }
                        ));
                    }
                    if rest_tie > 1e-9 {
                        formula.push_str(&format!(
                            "-{}[扣构造柱体积·按段长分摊]",
                            fmt_deduction(rest_tie)
                        ));
                    }
                    if rest_manual > 1e-9 {
                        formula.push_str(&format!("-{}[人工扣减]", fmt_deduction(rest_manual)));
                    }
                    let mut rest_row = CalcRow::item_from_measurement(
                        3,
                        Specialty::Civil,
                        format!("{volume_row_name}（无段ID汇总）"),
                        format!("MAX(0,{formula})"),
                        "m³",
                        format!(
                            "{mark_prefix}；{wall_desc}无段ID墙 {rest_count} 段汇总行（无中心线段 ID，如无端点 fallback 长，不能逐笔追溯，请核对），中心线长合计 {rest_len:.3}m；自动扣减合计 {rest_auto:.4}m³（门窗洞口 {rest_opening:.4}m³{}、柱重叠 {rest_column:.4}m³{}、构造柱 {rest_tie:.4}m³（分摊））{}，公式 MAX(0,(Σ长×高)×墙厚-自动扣减-人工扣减) 按 m³ 结算{material_txt}{pending_txt}{review_txt}",
                            if opening_apportioned {
                                "（分摊）"
                            } else {
                                "（本段）"
                            },
                            if rest_column_apportioned {
                                "（分摊）"
                            } else {
                                "（本段）"
                            },
                            if rest_manual > 1e-9 {
                                format!(
                                    "；人工扣减 {rest_manual:.4}m³（分开记账{}）",
                                    if rest_manual_notes.is_empty() {
                                        "，无说明待补".to_string()
                                    } else {
                                        format!("，说明：{}", rest_manual_notes.join("；"))
                                    }
                                )
                            } else {
                                String::new()
                            }
                        ),
                        &rest_meas,
                    );
                    rest_row.floor = floor.clone();
                    rest_row.item_feature =
                        format!("{t_mm}厚墙无段ID汇总按体积 m³ 结算，扣门窗洞口");
                    rows.push(rest_row);
                }
                if !unconfirmed_ids.is_empty() {
                    warnings.push(format!(
                        "{wall_desc}逐笔行 {} 段未人工确认（{}），已标待核对，请逐段确认后重算",
                        unconfirmed_ids.len(),
                        unconfirmed_ids.join("、")
                    ));
                }
                if !anomaly_ids.is_empty() {
                    warnings.push(format!(
                            "{wall_desc}逐笔行 {} 段带异常标记（{}：碎段/洞口宽超段长/自由端/来源不明/回填待核对），请逐段核对",
                            anomaly_ids.len(),
                            anomaly_ids.join("、")
                        ));
                }
                if !opening_incomplete_ids.is_empty() {
                    warnings.push(format!(
                            "{wall_desc}逐笔行 {} 段洞口扣减完整性待核对（{}：{}），未给逐段洞口不得当无洞口，请逐段填写或声明完整后重算",
                            opening_incomplete_ids.len(),
                            opening_incomplete_ids.join("、"),
                            opening_group_status.label()
                        ));
                }
                // 对账：无逐段高度/人工扣减/单段下限 0 时，逐笔和
                // 必须与分组口径组总量严格相等
                let plain = !any_clamped
                    && g.entries
                        .iter()
                        .all(|e| e.height_m.is_none() && e.manual_deduction_m3 <= 1e-9);
                if plain {
                    debug_assert!(
                        (total - volume).abs() < 1e-6,
                        "逐笔和 {total} 与组总量 {volume} 对账不平"
                    );
                }
                let diff = total - volume;
                // E4：对账差异阈值舍入级；无逐段高度/人工扣减/
                // 下限 0 时超舍入级即真差异，必须警告不得只写备注
                if plain && diff.abs() > GROUP_DIFF_ROUNDING_TOL_M3 {
                    warnings.push(format!(
                        "{wall_desc}逐段行合计 {total:.4}m³ 与分组口径组总量 {volume:.4}m³ 差 {diff:+.4}m³（超舍入级 {:.4}m³），且无逐段高度/人工扣减/单段下限0可解释，请核对逐段扣减完整性",
                        GROUP_DIFF_ROUNDING_TOL_M3
                    ));
                }
                let reconcile_txt = if diff.abs() <= GROUP_DIFF_ROUNDING_TOL_M3 {
                    format!(
                        "逐段行合计 {total:.4}m³ 与分组口径组总量 {volume:.4}m³ 对账一致（差 {diff:+.4}m³ 在舍入级内）"
                    )
                } else {
                    format!(
                        "逐段行合计 {total:.4}m³ 与分组口径组总量 {volume:.4}m³ 差 {diff:+.4}m³（{}，见逐段行备注）",
                        if plain {
                            "超舍入级且无逐段高度/人工扣减/单段下限0可解释，待核对"
                        } else {
                            "逐段高度/人工扣减/单段下限0所致"
                        }
                    )
                };
                let mut header = group_row(
                    2,
                    Specialty::Civil,
                    &format!("{volume_row_name}（组小计）"),
                    &mark_prefix,
                    &floor,
                );
                header.note.push_str(&format!(
                        "；{wall_desc}逐笔行组小计：{} 段中心线长合计 {:.3}m，展开见逐段行（一段一行、来源绑定段ID，组级分摊扣减在逐段公式/备注统一标「分摊」），本行是分组小计不单独计量；{reconcile_txt}{pending_txt}{review_txt}",
                        g.segments, g.centerline_m
                    ));
                Some((header, rows, total))
            } else {
                None
            };
            match segment_rows {
                Some((header, rows, total)) => {
                    // 预览合计以逐笔和为准（分组口径 volume 已先计入）
                    out.wall_volume_m3 += total - volume;
                    out.item_count += rows.len();
                    body.push(header);
                    body.extend(rows);
                }
                None => {
                    body.push(row);
                    out.item_count += 1;
                }
            }

            if p.include_wall_plaster {
                // beta.33 A1 有房间装修时室内面已由房间墙面计，
                // 墙体抹灰只计一面（外墙外侧等房间以外面），防重复；
                // 无房间时按设定面数（默认双面）。
                let has_room_faces = input
                    .rooms
                    .iter()
                    .any(|r| r.area_m2 >= p.shaft_area_threshold_m2 || r.force_decoration);
                let sides = if has_room_faces {
                    p.plaster_sides.min(1.0)
                } else {
                    p.plaster_sides
                };
                let sides_txt = if (sides - 2.0).abs() < 1e-9 {
                    "双面".to_string()
                } else if (sides - 1.0).abs() < 1e-9 {
                    "单面".to_string()
                } else {
                    format!("{}面", fmt_num(sides))
                };
                let plaster_name = match material {
                    WallMaterial::Masonry => {
                        format!("{t_mm}厚 墙面抹灰（{sides_txt}）")
                    }
                    WallMaterial::ShearWall => {
                        format!("{t_mm}厚 混凝土剪力墙抹灰（{sides_txt}）")
                    }
                    WallMaterial::Concrete => {
                        format!("{t_mm}厚 混凝土墙抹灰（{sides_txt}）")
                    }
                    WallMaterial::Unknown => {
                        format!("{t_mm}厚 墙面抹灰（材质待核对，{sides_txt}）")
                    }
                };
                let volume_kind_txt = match material {
                    WallMaterial::Masonry => "墙砌筑",
                    WallMaterial::ShearWall => "混凝土剪力墙体积",
                    WallMaterial::Concrete => "混凝土墙体积",
                    WallMaterial::Unknown => "墙体积（材质待核对）",
                };
                // v1.2.0 P0-2 抹灰与砌体统一净高口径；开关含梁侧才用毛层高
                let plaster_beam_h = if p.plaster_include_beam_side {
                    0.0
                } else {
                    beam_h
                };
                let plaster_height_expr = if plaster_beam_h > 0.0 {
                    let beam_expr = expr_or_literal(&p.beam_height_expr, plaster_beam_h);
                    format!("({storey_expr}[层高]-{beam_expr}[梁高])[按净高]")
                } else if beam_h > 0.0 {
                    format!("{storey_expr}[层高][含梁侧/按毛层高]")
                } else {
                    format!("{storey_expr}[层高]")
                };
                let plaster_net_expr = match &opening_meas {
                    Some(om) => format!(
                        "({}[墙中心线长:{mat_qual}{t_mm}厚]*{plaster_height_expr}-{}[扣门窗洞口])",
                        len_meas.id, om.id
                    ),
                    None => format!(
                        "{}[墙中心线长:{mat_qual}{t_mm}厚]*{plaster_height_expr}",
                        len_meas.id
                    ),
                };
                let plaster_basis_txt = if plaster_beam_h > 0.0 {
                    format!(
                        "抹灰高度按净高（层高{}-梁高{}={}m）",
                        fmt_num(p.storey_height_m),
                        fmt_num(plaster_beam_h),
                        fmt_num(p.storey_height_m - plaster_beam_h)
                    )
                } else if beam_h > 0.0 {
                    "抹灰高度含梁侧/按毛层高（口径开关已开）".to_string()
                } else {
                    "抹灰高度按层高".to_string()
                };
                let mut plaster = CalcRow::item_from_measurement(
                    2,
                    Specialty::Civil,
                    plaster_name,
                    // 抹灰下限 0：洞口封顶后净墙面至多为零，参数改动也不负
                    format!(
                        "MAX(0,{plaster_net_expr}*{}[抹灰{sides_txt}])",
                        fmt_num(sides)
                    ),
                    "m²",
                    format!(
                        "{mark_prefix}；{wall_desc}{sides_txt}抹灰按 m² 结算，单独进「墙体抹灰工程」分部（与{volume_kind_txt} m³ 分开计量、不得相加，不计入砌体工程小计；有房间时室内面由房间墙面计、本行只计一面防重复）；公式 MAX(0,（中心线长×抹灰高度-洞口面积）×面数)，{plaster_basis_txt}；{}",
                        if opening_meas.is_some() {
                            format!(
                                "已扣门窗洞口面积 {opening_area:.3}m²（抹灰按面积扣，不扣洞口/柱重叠体积）{pending_txt}{review_txt}"
                            )
                        } else {
                            format!("无门窗洞口面积可扣（请核对）{pending_txt}{review_txt}")
                        }
                    ),
                    &len_meas,
                );
                plaster.floor = floor.clone();
                plaster.item_feature = match material {
                    WallMaterial::Masonry => {
                        "墙体抹灰按面积 m² 结算，扣门窗洞口；非墙体体积".into()
                    }
                    WallMaterial::ShearWall => {
                        "混凝土剪力墙抹灰按面积 m² 结算，扣门窗洞口；非墙体体积".into()
                    }
                    WallMaterial::Concrete => {
                        "混凝土墙抹灰按面积 m² 结算，扣门窗洞口；非墙体体积".into()
                    }
                    WallMaterial::Unknown => {
                        "墙体抹灰（材质待核对）按面积 m² 结算，扣门窗洞口；非墙体体积".into()
                    }
                };
                plaster
                    .item_feature
                    .push_str(&format!("；{plaster_basis_txt}"));
                if !pending_txt.is_empty() {
                    plaster.item_feature.push_str("；待补参数（见备注）");
                }
                if !review_txt.is_empty() {
                    plaster.item_feature.push_str("；墙厚/洞口待核对（见备注）");
                }
                plaster_body.push(plaster);
                out.item_count += 1;
            }
        }
    }
    if unknown_segments > 0 {
        warnings.push(format!(
            "⚠ 本次生成含材质待指认墙 {unknown_segments}段 {unknown_volume_m3:.3}m³（默认勾选已计入墙体积总计、单独「墙工程（材质待核对）」分部，未计入砌体/混凝土量；汇总与导出同步明示，结算前须指认材质后重算）"
        ));
    }
    // 墙体抹灰单独成分部（beta.31 C3）：砌体/混凝土/未知各墙组
    // 抹灰 m² 汇总于此，砌体工程小计只含砌体墙体积 m³
    if !plaster_body.is_empty() {
        let mut plaster_group =
            group_row(1, Specialty::Civil, "墙体抹灰工程", &mark_prefix, &floor);
        plaster_group
            .note
            .push_str("；墙体抹灰按面积 m² 单独成分部，与墙体体积 m³ 分开计量，不计入砌体工程小计");
        body.push(plaster_group);
        body.extend(plaster_body);
    }

    // ---------- 柱：按柱高 mm 分组，截面合计×柱高 ----------
    struct ColGroup {
        section_total_m2: f64,
        count: u32,
        /// 柱高取自层高（待补参数判定用）
        height_from_storey: bool,
        layers: Vec<String>,
        sources: Vec<String>,
    }
    let mut col_groups: BTreeMap<i64, ColGroup> = BTreeMap::new();
    for (i, c) in input.columns.iter().enumerate() {
        check_positive(&format!("第{}组柱截面面积", i + 1), c.section_area_m2_each)?;
        if c.count == 0 {
            return Err(format!("第{}组柱根数为 0", i + 1));
        }
        let h = c.height_m.unwrap_or_else(|| p.column_height());
        check_positive(&format!("第{}组柱高", i + 1), h)?;
        let g = col_groups.entry(mm(h)).or_insert_with(|| ColGroup {
            section_total_m2: 0.0,
            count: 0,
            height_from_storey: false,
            layers: Vec::new(),
            sources: Vec::new(),
        });
        g.section_total_m2 += c.section_area_m2_each * c.count as f64;
        g.count += c.count;
        g.height_from_storey |= c.height_m.is_none() && p.column_height_m.is_none();
        push_unique(&mut g.layers, c.layer.trim());
        push_unique(&mut g.sources, c.source_label.trim());
    }
    if !col_groups.is_empty() {
        body.push(group_row(
            1,
            Specialty::Civil,
            "柱工程",
            &mark_prefix,
            &floor,
        ));
        for (h_mm, g) in &col_groups {
            let meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Area,
                g.section_total_m2,
                "m²",
                format!("{meas_prefix} / 柱截面合计（柱高{h_mm}，{}根）", g.count),
            );
            // 柱高与参数柱高一致时引用表达式（参数联动），否则字面量
            let h_expr = if *h_mm == mm(p.column_height()) {
                column_expr.clone()
            } else {
                fmt_num(*h_mm as f64 / 1000.0)
            };
            let src = source_text(&g.layers, &g.sources);
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                format!("柱混凝土体积（{}根）", g.count),
                format!("{}[柱截面合计]*{h_expr}[柱高]", meas.id),
                "m³",
                format!(
                    "{mark_prefix}；柱 {} 根，截面合计 {:.3}m²{src}；公式截面合计×柱高按 m³ 结算{}",
                    g.count,
                    g.section_total_m2,
                    if g.height_from_storey {
                        storey_pending_txt.as_str()
                    } else {
                        ""
                    }
                ),
                &meas,
            );
            row.floor = floor.clone();
            row.item_feature = "柱混凝土按体积 m³ 结算".into();
            body.push(row);
            out.item_count += 1;
        }
    }

    // ---------- beta.35 A8 构造柱：按编号一行混凝土 m³ ----------
    if !tie_groups.is_empty() {
        body.push(group_row(
            1,
            Specialty::Civil,
            "构造柱工程",
            &mark_prefix,
            &floor,
        ));
        for g in &tie_groups {
            let meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Count,
                g.count as f64,
                "根",
                format!("{meas_prefix} / 构造柱{}根数", g.code),
            );
            let src = source_text(&g.layers, &g.sources);
            let along_mm = mm(g.width_m + g.tooth_m);
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                format!(
                    "构造柱 {} {}×{}（{}根）",
                    g.code,
                    mm(g.width_m),
                    mm(g.depth_m),
                    g.count
                ),
                format!(
                    "{}[构造柱{}根数]*({}[截面宽]+{}[马牙槎总宽])*{}[截面深]*{}[柱高]",
                    meas.id,
                    g.code,
                    fmt_num(g.width_m),
                    fmt_num(g.tooth_m),
                    fmt_num(g.depth_m),
                    fmt_num(g.height_m)
                ),
                "m³",
                format!(
                    "{mark_prefix}；构造柱 {} 按 GZ 标注计数 {} 根{src}；截面 {}×{}mm、马牙槎总宽 {}mm（沿墙含槎长 {}mm）、柱高 {}m，公式根数×(宽+马牙槎)×深×柱高按 m³ 结算；与砌体重叠部分已从砌体墙体积扣除{}",
                    g.code,
                    g.count,
                    mm(g.width_m),
                    mm(g.depth_m),
                    mm(g.tooth_m),
                    along_mm,
                    fmt_num(g.height_m),
                    if g.section_confirmed {
                        ""
                    } else {
                        "；待补构造柱截面/柱高：当前为占位推定，请在生成预览填写后重算"
                    }
                ),
                &meas,
            );
            row.floor = floor.clone();
            row.item_feature = format!(
                "构造柱{}混凝土按体积 m³ 结算，截面含马牙槎{}",
                g.code,
                if g.section_confirmed {
                    ""
                } else {
                    "；待补截面/柱高"
                }
            );
            body.push(row);
            out.item_count += 1;
        }
    }

    // ---------- 梁：按宽×高规格分组，总长×宽×高 ----------
    struct BeamGroup {
        total_length_m: f64,
        count: u32,
        layers: Vec<String>,
        sources: Vec<String>,
    }
    let mut beam_groups: BTreeMap<(i64, i64), BeamGroup> = BTreeMap::new();
    for (i, b) in input.beams.iter().enumerate() {
        check_positive(&format!("第{}组梁长", i + 1), b.length_m)?;
        check_positive(&format!("第{}组梁宽", i + 1), b.width_m)?;
        check_positive(&format!("第{}组梁高", i + 1), b.height_m)?;
        if b.count == 0 {
            return Err(format!("第{}组梁根数为 0", i + 1));
        }
        let g = beam_groups
            .entry((mm(b.width_m), mm(b.height_m)))
            .or_insert_with(|| BeamGroup {
                total_length_m: 0.0,
                count: 0,
                layers: Vec::new(),
                sources: Vec::new(),
            });
        g.total_length_m += b.length_m * b.count as f64;
        g.count += b.count;
        push_unique(&mut g.layers, b.layer.trim());
        push_unique(&mut g.sources, b.source_label.trim());
    }
    if !beam_groups.is_empty() {
        body.push(group_row(
            1,
            Specialty::Civil,
            "梁工程",
            &mark_prefix,
            &floor,
        ));
        for ((w_mm, h_mm), g) in &beam_groups {
            let meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Length,
                g.total_length_m,
                "m",
                format!("{meas_prefix} / 梁总长（{w_mm}×{h_mm}）"),
            );
            let src = source_text(&g.layers, &g.sources);
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                format!("梁混凝土体积（{w_mm}×{h_mm}，{}根）", g.count),
                format!(
                    "{}[梁总长]*{}[梁宽]*{}[梁高]",
                    meas.id,
                    fmt_num(*w_mm as f64 / 1000.0),
                    fmt_num(*h_mm as f64 / 1000.0)
                ),
                "m³",
                format!(
                    "{mark_prefix}；梁 {w_mm}×{h_mm} 共 {} 根，总长 {:.3}m{src}；公式长×宽×高按 m³ 结算",
                    g.count, g.total_length_m
                ),
                &meas,
            );
            row.floor = floor.clone();
            row.item_feature = format!("梁 {w_mm}×{h_mm} 混凝土按体积 m³ 结算");
            body.push(row);
            out.item_count += 1;
        }
    }

    // ---------- 门窗：每规格一行樘，公式=个数（引用个数 量测） ----------
    if !dw_groups.is_empty() {
        body.push(group_row(
            1,
            Specialty::Civil,
            "门窗工程",
            &mark_prefix,
            &floor,
        ));
        for ((kind, w_mm, h_mm, _code_key), g) in &dw_groups {
            let spec = format!("{w_mm}×{h_mm}");
            // 行名带编号：「门 M0921 900×2100」；无编号保持「门 900×2100」
            let code_txt = match &g.spec_code {
                Some(code) => format!("{code} "),
                None => String::new(),
            };
            let meas = meas_alloc.upsert(
                first_layer(&g.layers),
                MeasureKind::Count,
                g.count as f64,
                "樘",
                format!("{meas_prefix} / {}{code_txt}{spec}个数", kind.label()),
            );
            let opening_area = (*w_mm as f64 / 1000.0) * (*h_mm as f64 / 1000.0) * g.count as f64;
            let src = source_text(&g.layers, &g.sources);
            let mismatch_txt = if g.code_mismatch {
                "；编号推算与本行规格/类别不一致，请按门窗表核对（表内尺寸优先）"
            } else {
                ""
            };
            // 规格宽 50mm 归并备注原宽（原宽恰为规格宽时不备注）
            let merged_originals: Vec<String> = g
                .original_widths_mm
                .iter()
                .filter(|w| *w != w_mm)
                .map(|w| format!("{w}mm"))
                .collect();
            let unmounted_txt = if g.unmounted_count > 0 {
                format!(
                    "；其中未挂载 {} 樘（洞口面积 {:.3}m²）未落到任何墙段，不扣墙体积/抹灰，请核对",
                    g.unmounted_count, g.unmounted_area_m2
                )
            } else {
                String::new()
            };
            let width_merge_txt = if merged_originals.is_empty() {
                String::new()
            } else {
                format!(
                    "；规格宽按50mm模数归并：原宽{}归并{w_mm}mm，洞口面积按归并宽计，请按门窗表核对",
                    merged_originals.join("、")
                )
            };
            let mut row = CalcRow::item_from_measurement(
                2,
                Specialty::Civil,
                format!("{} {code_txt}{spec}", kind.label()),
                format!("{}[{}{code_txt}{spec}个数]", meas.id, kind.label()),
                "樘",
                format!(
                    "{mark_prefix}；{} {code_txt}{spec} 共 {} 樘{src}；按规格以樘计量（不按面积结算）；洞口面积合计 {opening_area:.3}m² 仅供墙体/抹灰扣减{unmounted_txt}{mismatch_txt}{width_merge_txt}",
                    kind.label(),
                    g.count
                ),
                &meas,
            );
            row.floor = floor.clone();
            row.item_feature = match &g.spec_code {
                Some(code) => format!("{}编号{code}，规格 {spec}，按樘计量", kind.label()),
                None => format!("{}规格 {spec}，按樘计量", kind.label()),
            };
            if g.unmounted_count > 0 {
                row.item_feature
                    .push_str(&format!("；未挂载{}樘不扣墙", g.unmounted_count));
            }
            if g.code_mismatch {
                row.item_feature.push_str("；编号与规格不一致待核对");
            }
            if g.height_unconfirmed {
                row.note.push_str("；待补门窗高度：本行高度为占位默认值（门2.1/窗1.5m），请在生成预览按类型+宽度分组填写或导入门窗表后重算");
                row.item_feature.push_str("；待补门窗高度");
            }
            if !width_merge_txt.is_empty() {
                row.item_feature.push_str(&format!(
                    "；原宽{}归并{w_mm}mm待核对",
                    merged_originals.join("、")
                ));
            }
            body.push(row);
            out.item_count += 1;
        }
    }

    // ---------- 房间：地面/踢脚/墙面 m²（复用 rooms 联动） ----------
    // beta.31 C1：逐间明细按类型收集为子行，组末汇总行引用子行
    // 变量求和作结算行（子行带 SUMMARY_DETAIL_MARK 不双计）
    if !input.rooms.is_empty() {
        // 先收集逐间子行：全部房间被井道判定跳过时不留空「房间装修」分部
        // 下标与 build_room_rows 三行顺序一致：[地面, 踢脚线, 墙面]
        let mut room_details: [Vec<CalcRow>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut room_names: Vec<String> = Vec::new();
        let mut generated_room_seq = 0usize;
        // 子行/汇总行引用代码前缀：图纸+分幅，防同图多幅变量重名串行
        let var_prefix = sanitize_var_prefix(&format!("{drawing_id}{scope_tag}"));
        let mut name_seen: BTreeMap<String, usize> = BTreeMap::new();
        for (i, room) in input.rooms.iter().enumerate() {
            let raw_name = room.name.trim();
            if raw_name.is_empty() {
                return Err(format!("第{}个房间名不能为空", i + 1));
            }
            check_positive(&format!("房间「{raw_name}」面积"), room.area_m2)?;
            // 井道判定（beta.29 A6）：净面积 < 阈值默认井道/待核对，
            // 不生成装修行（也不建量测）；人工勾回才生成
            let is_small =
                p.shaft_area_threshold_m2 > 0.0 && room.area_m2 < p.shaft_area_threshold_m2;
            if is_small && !room.force_decoration {
                warnings.push(format!(
                    "房间「{raw_name}」净面积 {:.3}m² 小于井道阈值 {}m²，默认按井道/待核对处理，未生成装修行；如确为房间请勾回后重算",
                    room.area_m2,
                    fmt_num(p.shaft_area_threshold_m2)
                ));
                out.skipped_shaft_rooms.push(raw_name.to_string());
                continue;
            }
            // 房名噪声（F/S/DT9/FM1 等编号）不是房名：改「房间N」
            // 生成并警告，面积/周长照常计量（空间本身可能真实存在）
            let renamed;
            let name = if is_room_name_noise(raw_name) {
                renamed = format!("房间{}", i + 1);
                warnings.push(format!(
                    "房间名「{raw_name}」疑似轴线/设备/门窗编号噪声，已改名为「{renamed}」生成，请核对房名"
                ));
                renamed.as_str()
            } else {
                raw_name
            };
            check_positive(&format!("房间「{name}」周长"), room.perimeter_m)?;
            check_non_negative(
                &format!("房间「{name}」门洞宽合计"),
                room.door_width_total_m,
            )?;
            check_non_negative(&format!("房间「{name}」墙面洞口面积"), room.opening_area_m2)?;
            if room.door_width_total_m >= room.perimeter_m && room.door_width_total_m > 0.0 {
                warnings.push(format!(
                    "房间「{name}」门洞宽合计 {:.3}m 已达到/超过周长 {:.3}m，踢脚线净长为负或零，请核对",
                    room.door_width_total_m, room.perimeter_m
                ));
            }
            // 同名房间量测标签加序号防 upsert 串行
            let nth = {
                let e = name_seen.entry(name.to_string()).or_insert(0);
                *e += 1;
                *e
            };
            let name_tag = if nth > 1 {
                format!("{name}#{nth}")
            } else {
                name.to_string()
            };
            let area_meas = meas_alloc.upsert(
                room.layer.trim(),
                MeasureKind::Area,
                room.area_m2,
                "m²",
                format!("{meas_prefix} / 房间「{name_tag}」面积"),
            );
            let peri_meas = meas_alloc.upsert(
                room.layer.trim(),
                MeasureKind::Length,
                room.perimeter_m,
                "m",
                format!("{meas_prefix} / 房间「{name_tag}」周长"),
            );
            let opening_meas = if room.opening_area_m2 > 1e-9 {
                Some(meas_alloc.upsert(
                    room.layer.trim(),
                    MeasureKind::Area,
                    room.opening_area_m2,
                    "m²",
                    format!(
                        "{meas_prefix} / 房间「{name_tag}」墙面洞口面积（仅供墙面扣减，不作结算）"
                    ),
                ))
            } else {
                None
            };
            let mut link = RoomLinkInput::new(name, area_meas, peri_meas);
            link.floor = floor.clone();
            link.storey_height_expr = storey_expr.clone();
            link.skirting_height_expr = skirting_expr.clone();
            link.door_width_m = room.door_width_total_m;
            link.wall_opening_measurement = opening_meas;
            link.storey_height_m = Some(p.storey_height_m);
            link.skirting_height_m = Some(p.skirting_height_m);
            // 子行 level 3：L1 房间装修 > L2 类型组 > L3 逐间子行/汇总行
            let result = build_room_rows(3, &link)?;
            generated_room_seq += 1;
            room_names.push(name_tag.clone());
            for (kind_idx, mut row) in result.rows.into_iter().enumerate() {
                let (kind_txt, summary_name) = match kind_idx {
                    0 => ("地面", "地面汇总"),
                    1 => ("踢脚", "踢脚线汇总"),
                    _ => ("墙面", "墙面汇总"),
                };
                // 引用代码供组末汇总行公式引用子行（单源追溯：
                // 改子行公式/量测，汇总随之联动）
                row.var_name = format!("{var_prefix}房{generated_room_seq}{kind_txt}");
                // 部位（beta.7）：逐间子行部位即房间名，比分幅/楼层更精确，
                // 生成收尾的统一带入只填空部位、不覆盖此处
                row.location = name_tag.clone();
                row.note = format!("{mark_prefix}；{}", row.note);
                // 房间墙面行用到层高：缺参数时标待补（地面/踢脚不用层高，不标）
                if row.name.ends_with("墙面") {
                    row.note.push_str(&storey_pending_txt);
                }
                if is_small && room.force_decoration {
                    row.note.push_str(&format!(
                        "；净面积 {:.3}m² 小于井道阈值 {}m²，人工勾回生成装修行（待核对）",
                        room.area_m2,
                        fmt_num(p.shaft_area_threshold_m2)
                    ));
                }
                if !room.source_label.trim().is_empty() {
                    row.note
                        .push_str(&format!("；来源[{}]", room.source_label.trim()));
                }
                row.note.push_str(&format!(
                    "；{SUMMARY_DETAIL_MARK}逐间明细子行，只作「{summary_name}」公式引用与导出附表追溯，不参与小计/汇总/清单聚合（汇总行是结算行，防双计，勿删标记）"
                ));
                if floor_count > 1 {
                    row.note
                        .push_str(&format!("；子行单层量，汇总行件数×{floor_count}"));
                }
                room_details[kind_idx].push(row);
                out.item_count += 1;
            }
        }
        if !room_names.is_empty() {
            body.push(group_row(
                1,
                Specialty::Decoration,
                "房间装修",
                &mark_prefix,
                &floor,
            ));
            // 三类汇总：类型组默认折叠（组小计=汇总值，展开见逐间
            // 子行与组末汇总行）；汇总行公式引用子行变量求和
            let type_meta = [
                (
                    "地面工程",
                    "地面汇总",
                    "地面按面积 m² 结算（逐间明细见子行）",
                ),
                (
                    "踢脚线工程",
                    "踢脚线汇总",
                    "踢脚线按面积 m² 结算（逐间明细见子行）",
                ),
                (
                    "墙面工程",
                    "墙面汇总",
                    "墙面抹灰/涂料按面积 m² 结算，扣门窗洞口；非墙体体积（逐间明细见子行）",
                ),
            ];
            for (kind_idx, (group_name, summary_name, feature)) in type_meta.into_iter().enumerate()
            {
                let details = std::mem::take(&mut room_details[kind_idx]);
                let mut group =
                    group_row(2, Specialty::Decoration, group_name, &mark_prefix, &floor);
                group.collapsed = true;
                group.note.push_str(&format!(
                    "；逐间明细子行展开查看，组末「{summary_name}」为结算行，子行不重复计入小计/清单"
                ));
                body.push(group);
                let formula = details
                    .iter()
                    .map(|r| format!("{}[{}]", r.var_name, r.name.replace(['[', ']'], "")))
                    .collect::<Vec<_>>()
                    .join("+");
                body.extend(details);
                let mut summary = CalcRow::item(
                    3,
                    Specialty::Decoration,
                    format!("{var_prefix}{summary_name}"),
                    summary_name,
                    formula,
                    "1",
                    "m²",
                    format!(
                        "{mark_prefix}；{summary_name} = {} 间逐间子行之和（{}），公式引用子行变量；子行带汇总子行标记只作附表追溯、不参与聚合，本行是结算行不双计{}",
                        room_names.len(),
                        room_names.join("、"),
                        if summary_name == "墙面汇总" {
                            storey_pending_txt.as_str()
                        } else {
                            ""
                        }
                    ),
                );
                summary.floor = floor.clone();
                summary.item_feature = feature.into();
                summary.source_label = Some(format!("逐间子行汇总（{}）", room_names.join("、")));
                body.push(summary);
                out.item_count += 1;
            }
        }
    }

    // 房间覆盖率自检：带建筑面积估算时房间净面积占比 <60% 警告
    if let Some(estimate) = input.estimated_building_area_m2 {
        check_positive("图幅建筑面积估算", estimate)?;
        if !input.rooms.is_empty() {
            let areas: Vec<f64> = input.rooms.iter().map(|r| r.area_m2).collect();
            let coverage = check_room_coverage(&areas, Some(estimate));
            if let Some(w) = &coverage.warning {
                warnings.push(w.clone());
            }
            out.room_coverage = Some(coverage);
        }
    }

    if out.item_count == 0 {
        if !out.skipped_shaft_rooms.is_empty() {
            return Err(format!(
                "自动算量无可生成项：{} 个房间净面积小于井道阈值 {}m² 已按井道/待核对跳过（{}），且无墙/柱/梁/门窗输入；如确为房间请勾回后重算",
                out.skipped_shaft_rooms.len(),
                fmt_num(p.shaft_area_threshold_m2),
                out.skipped_shaft_rooms.join("、")
            ));
        }
        return Err("自动算量无可生成项：墙/柱/梁/门窗/房间输入均为空，请先识别或量测构件".into());
    }

    // 同型楼层件数（beta.29 A4）：公式为单层量，件数列乘层数；
    // 预览合计同步乘件数与求值口径一致。=1 保持原样不改行。
    // 房间逐间子行例外（beta.31 C1）：子行保持单层量、只汇总行
    // 乘件数——子行变量值含其件数，子行与汇总行同乘会双乘层数
    if floor_count > 1 {
        for row in body
            .iter_mut()
            .filter(|r| r.kind == RowKind::Item && !is_summary_detail_row(r))
        {
            row.count_expr = floor_count.to_string();
            row.note.push_str(&format!(
                "；件数×{floor_count}（同型{floor_count}层，公式为单层量）"
            ));
        }
        out.wall_volume_m3 *= floor_count as f64;
        out.door_count *= floor_count;
        out.window_count *= floor_count;
        out.door_window_count *= floor_count;
        out.tie_column_count *= floor_count;
        out.tie_column_volume_m3 *= floor_count as f64;
        out.tie_column_masonry_deduction_m3 *= floor_count as f64;
    }

    // 部位带入（beta.7）：明细行部位为空时由分幅名（scope_tag
    // 去内部哈希）/楼层名带入，两者都有且不同时「分幅·楼层」
    // 并列（与根分部名同口径）；分幅与楼层皆无则留空，不拿
    // drawing_id 等标识冒充部位。逐间子行已填房间名不覆盖；
    // 分组行不填（部位是明细行属性）。app 层可再按区域细化。
    let scope_display = scope_tag
        .split('#')
        .next()
        .unwrap_or(&scope_tag)
        .trim()
        .to_string();
    let auto_location = match (scope_display.is_empty(), floor.is_empty()) {
        (false, false) if scope_display != floor => format!("{scope_display}·{floor}"),
        (false, _) => scope_display,
        (true, false) => floor.clone(),
        (true, true) => String::new(),
    };
    if !auto_location.is_empty() {
        for row in body
            .iter_mut()
            .filter(|r| r.kind == RowKind::Item && r.location.trim().is_empty())
        {
            row.location = auto_location.clone();
        }
    }

    // 每幅一个根分部：分部名带 tag/楼层/同型层数（如有），
    // 全无时保持旧名「自动算量（自动生成）」
    let mut root_parts: Vec<String> = Vec::new();
    if !scope_tag.is_empty() {
        // beta.33 显示名去掉内部哈希（平面图幅1#697b92d9→平面图幅1）
        root_parts.push(
            scope_tag
                .split('#')
                .next()
                .unwrap_or(&scope_tag)
                .to_string(),
        );
    }
    if !floor.is_empty() && floor != scope_tag {
        root_parts.push(floor.clone());
    }
    if floor_count > 1 {
        root_parts.push(format!("{floor_count}层同型"));
    }
    let root_name = if root_parts.is_empty() {
        "自动算量（自动生成）".to_string()
    } else {
        format!("自动算量（{}）", root_parts.join("·"))
    };
    let scope_txt = if scope_tag.is_empty() {
        String::new()
    } else {
        format!(
            "；本分部为分幅「{}」，重复生成只替换本幅旧行、同图其他分幅保留",
            scope_tag.split('#').next().unwrap_or(&scope_tag)
        )
    };
    let floor_count_txt = if floor_count > 1 {
        format!("；同型{floor_count}层，明细行件数列×{floor_count}（公式为单层量）")
    } else {
        String::new()
    };
    let mut root = CalcRow::group(0, Specialty::Civil, root_name);
    root.note = format!(
        "{mark_prefix}；单一自动算量入口生成（墙/柱/梁按 m³、抹灰/房间按 m²、门窗按规格以樘计量，洞口面积仅供扣减）；重复生成自动替换本图纸本分幅旧 {AUTO_TAKEOFF_MARK} 及旧入口标记行，人工覆盖/锁定行保留；候选为推定必须人工核对{scope_txt}{floor_count_txt}"
    );
    root.floor = floor;
    out.rows.push(root);
    out.rows.extend(body);
    out.measurements = meas_alloc.into_measurements();
    out.warnings = warnings;
    Ok(out)
}

/// 一步落 doc：先纯生成（失败不改 doc），再清旧自动行（含旧两标记，
/// 人工覆盖/锁定保留）、量测按 id upsert 进 `doc.measurements`、追加
/// 新行树。重复调用行数不变（防双入口重复计量）。
/// 返回结果含 `removed_old_rows` / `retained_manual_rows` 供状态栏提示；
/// 保留的人工行若与新行同项，须人工处理（warnings 不代替该提示）。
pub fn apply_auto_takeoff(
    doc: &mut ProjectDoc,
    input: &AutoTakeoffInput,
) -> Result<AutoTakeoffOutput, String> {
    let mut out = build_auto_takeoff(input, &doc.measurements)?;
    let cleared = clear_auto_takeoff_rows_scoped(
        &mut doc.rows,
        &input.params.drawing_id,
        &input.params.scope_tag,
    );
    out.removed_old_rows = cleared.removed;
    out.retained_manual_rows = cleared.retained_manual;
    for meas in &out.measurements {
        if let Some(existing) = doc.measurements.iter_mut().find(|m| m.id == meas.id) {
            *existing = meas.clone();
        } else {
            doc.measurements.push(meas.clone());
        }
    }
    doc.rows.extend(out.rows.iter().cloned());
    Ok(out)
}

// ---------- 内部工具 ----------

fn validate_params(p: &AutoTakeoffParams) -> Result<(), String> {
    if p.drawing_id.trim().is_empty() {
        return Err("自动算量参数 drawing_id 不能为空（如 \"D01\"）".into());
    }
    if p.scope_tag.contains(['〔', '〕']) || p.scope_tag.chars().any(|c| c.is_control()) {
        return Err("自动算量参数 scope_tag 不得含〔〕或控制字符（分幅标记匹配用）".into());
    }
    if p.floor_count == 0 {
        return Err("自动算量参数 floor_count（同型楼层件数）必须 ≥1".into());
    }
    check_non_negative(
        "井道判定阈值 shaft_area_threshold_m2",
        p.shaft_area_threshold_m2,
    )?;
    check_positive("层高", p.storey_height_m)?;
    check_positive("默认墙厚", p.default_wall_thickness_m)?;
    if let Some(h) = p.column_height_m {
        check_positive("柱高", h)?;
    }
    check_non_negative("踢脚高", p.skirting_height_m)?;
    if p.include_wall_plaster {
        check_positive("抹灰面数", p.plaster_sides)?;
    }
    for (name, expr) in [
        ("层高表达式", &p.storey_height_expr),
        ("默认墙厚表达式", &p.default_wall_thickness_expr),
        ("柱高表达式", &p.column_height_expr),
        ("踢脚高表达式", &p.skirting_height_expr),
    ] {
        if let Some(e) = expr {
            if e.trim().is_empty() {
                return Err(format!("{name}不能为空串（不用参数联动时传 None）"));
            }
        }
    }
    Ok(())
}

fn check_positive(name: &str, v: f64) -> Result<(), String> {
    if !v.is_finite() || v <= 0.0 {
        return Err(format!("{name}必须为正有限数（当前 {v}）"));
    }
    Ok(())
}

fn check_non_negative(name: &str, v: f64) -> Result<(), String> {
    if !v.is_finite() || v < 0.0 {
        return Err(format!("{name}必须为非负有限数（当前 {v}）"));
    }
    Ok(())
}

/// 米 → mm 归整（分组键）：0.24→240，0.897→897（规格已由 app 归整时不变）。
fn mm(v_m: f64) -> i64 {
    (v_m * 1000.0).round() as i64
}

/// 常用墙厚（mm）：墙厚归并的目标值集合。
pub const COMMON_WALL_THICKNESS_MM: [i64; 8] = [100, 120, 180, 200, 240, 250, 300, 370];
/// 墙厚归并容差（mm）：距最近常用厚不超过此值才归并。
pub const WALL_THICKNESS_SNAP_TOL_MM: i64 = 30;
/// 门窗规格宽归并模数（mm）。
pub const DOOR_WINDOW_WIDTH_STEP_MM: i64 = 50;

/// 墙厚归并结果：分组墙厚 + 待核对说明（恰为常用厚时无说明）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WallThicknessNormalization {
    /// 原始墙厚（mm，米制输入归整后）
    pub raw_mm: i64,
    /// 分组墙厚（mm）：归并后的常用厚，或远离常用厚时保留的原厚
    pub group_mm: i64,
    /// 是否归并到了常用厚（原厚恰为常用厚时为 false，无需归并）
    pub snapped: bool,
    /// 待核对说明（归并/保留原厚均有；恰为常用厚为 None）
    pub note: Option<String>,
}

/// 墙厚归并：距最近常用厚 ≤30mm 归并该常用厚（270→250、320→300；
/// 等距如 220 距 200/240 均为 20mm，取较小者——量测厚常含粉刷层），
/// 远离常用厚保留原厚。两种非恰为常用厚的情况都带「待核对」说明，
/// 调用方须进 warnings/行备注，不得悄悄改厚。
pub fn normalize_wall_thickness_mm(raw_mm: i64) -> WallThicknessNormalization {
    // 最近常用厚（等距取较小者：严格小于才更新，天然保留先到的小值）
    let mut nearest = COMMON_WALL_THICKNESS_MM[0];
    let mut nearest_diff = (raw_mm - nearest).abs();
    for &t in &COMMON_WALL_THICKNESS_MM[1..] {
        let diff = (raw_mm - t).abs();
        if diff < nearest_diff {
            nearest = t;
            nearest_diff = diff;
        }
    }
    if nearest_diff == 0 {
        WallThicknessNormalization {
            raw_mm,
            group_mm: raw_mm,
            snapped: false,
            note: None,
        }
    } else if nearest_diff <= WALL_THICKNESS_SNAP_TOL_MM {
        WallThicknessNormalization {
            raw_mm,
            group_mm: nearest,
            snapped: true,
            note: Some(format!(
                "墙厚{raw_mm}mm归并最近常用厚{nearest}mm，待核对（量测厚可能含粉刷层，请按图纸墙厚核对）"
            )),
        }
    } else {
        WallThicknessNormalization {
            raw_mm,
            group_mm: raw_mm,
            snapped: false,
            note: Some(format!(
                "墙厚{raw_mm}mm远离常用厚（最近{nearest}mm，差{nearest_diff}mm），保留原厚分组，待核对"
            )),
        }
    }
}

/// 门窗规格宽按 50mm 模数归并：731→750、975→1000、981→1000
/// （恰在半模数如 975 按四舍五入进位）。原宽由调用方备注保留。
pub fn normalize_door_window_width_mm(raw_mm: i64) -> i64 {
    let step = DOOR_WINDOW_WIDTH_STEP_MM as f64;
    (((raw_mm as f64 / step).round() * step) as i64).max(DOOR_WINDOW_WIDTH_STEP_MM)
}

/// 墙厚归并待核对说明进 warnings（同一说明只进一次）。
fn push_thickness_note(
    warnings: &mut Vec<String>,
    seen: &mut HashSet<String>,
    norm: &WallThicknessNormalization,
) {
    if let Some(note) = &norm.note
        && seen.insert(note.clone())
    {
        warnings.push(note.clone());
    }
}

/// 扣减体积公式字面量：保留 6 位小数去尾零，与预览体积口径一致。
fn fmt_deduction(v: f64) -> String {
    let s = format!("{v:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// 逐笔行参数快照（审计留痕）：生成时实际层高，及实际扣的
/// 梁高（`beam_h` 为本组有效梁高，砌体且参数有效时 >0；
/// 未扣梁高/混凝土墙不写梁高，不臆造）。如 `层高=5.5m 梁高=0.6m`。
fn segment_param_snapshot(p: &AutoTakeoffParams, beam_h: f64) -> String {
    if beam_h > 0.0 {
        format!(
            "层高={}m 梁高={}m",
            fmt_num(p.storey_height_m),
            fmt_num(beam_h)
        )
    } else {
        format!("层高={}m", fmt_num(p.storey_height_m))
    }
}

fn fmt_num(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn expr_or_literal(expr: &Option<String>, value: f64) -> String {
    match expr {
        Some(e) => e.trim().to_string(),
        None => fmt_num(value),
    }
}

fn push_unique(list: &mut Vec<String>, v: &str) {
    if !v.is_empty() && !list.iter().any(|x| x == v) {
        list.push(v.to_string());
    }
}

fn first_layer(layers: &[String]) -> &str {
    layers.first().map(|s| s.as_str()).unwrap_or_default()
}

fn source_text(layers: &[String], sources: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !layers.is_empty() {
        parts.push(format!("图层[{}]", layers.join("/")));
    }
    if !sources.is_empty() {
        parts.push(format!("来源[{}]", sources.join("；")));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("，{}", parts.join("，"))
    }
}

/// 墙材质限定词（行名/量测标签/公式注释）：砌体为空保持旧格式，
/// 混凝土/未知带限定与砌体同厚组区分。
fn wall_material_qualifier(material: WallMaterial) -> &'static str {
    match material {
        WallMaterial::Masonry => "",
        WallMaterial::ShearWall => "混凝土剪力",
        WallMaterial::Concrete => "混凝土",
        WallMaterial::Unknown => "材质待核对",
    }
}

/// 墙组描述（如「240厚墙」「混凝土200厚墙」「材质待核对240厚墙」）。
fn wall_group_desc(material: WallMaterial, t_mm: i64) -> String {
    format!("{}{t_mm}厚墙", wall_material_qualifier(material))
}

/// 引用代码前缀净化（beta.31 C1 房间子行/汇总行变量）：保留
/// 字母/数字/下划线/中文，其余转下划线；空或数字开头补 `S`，
/// 保证是合法公式标识符且不与 `R<数字>` 行号保留名冲突
/// （后续拼接含「房/汇总」汉字，天然非纯 R 序号）。
fn sanitize_var_prefix(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        s.insert(0, 'S');
    }
    s
}

fn group_row(
    level: u8,
    specialty: Specialty,
    name: &str,
    mark_prefix: &str,
    floor: &str,
) -> CalcRow {
    let mut g = CalcRow::group(level, specialty, name);
    g.note = mark_prefix.to_string();
    g.floor = floor.to_string();
    debug_assert_eq!(g.kind, RowKind::Group);
    g
}

/// 量测分配器：按标签 upsert（同标签复用旧 id 更新数值，不堆叠），
/// 新量测分配 `{drawing_id}_M###` 且不与已有 id 冲突。
struct MeasAllocator {
    drawing_id: String,
    by_label: BTreeMap<String, MeasurementRecord>,
    used_ids: HashSet<String>,
    order: Vec<String>,
}

impl MeasAllocator {
    fn new(drawing_id: &str, existing: &[MeasurementRecord]) -> Self {
        Self {
            drawing_id: drawing_id.to_string(),
            by_label: existing
                .iter()
                .map(|m| (m.label.clone(), m.clone()))
                .collect(),
            used_ids: existing.iter().map(|m| m.id.clone()).collect(),
            order: Vec::new(),
        }
    }

    fn upsert(
        &mut self,
        layer: &str,
        kind: MeasureKind,
        raw_value: f64,
        unit: &str,
        label: String,
    ) -> MeasurementRecord {
        if let Some(m) = self.by_label.get_mut(&label) {
            m.raw_value = raw_value;
            m.kind = kind;
            m.unit = unit.to_string();
            if !layer.trim().is_empty() {
                m.layer = layer.trim().to_string();
            }
            let rec = m.clone();
            if !self.order.contains(&label) {
                self.order.push(label);
            }
            return rec;
        }
        let prefix = format!("{}_M", self.drawing_id);
        let mut n = 1usize;
        loop {
            let id = format!("{prefix}{n:03}");
            if !self.used_ids.contains(&id) {
                self.used_ids.insert(id.clone());
                let rec = MeasurementRecord {
                    id,
                    drawing_id: self.drawing_id.clone(),
                    layer: layer.trim().to_string(),
                    kind,
                    raw_value,
                    unit: unit.to_string(),
                    label: label.clone(),
                };
                self.by_label.insert(label.clone(), rec.clone());
                self.order.push(label);
                return rec;
            }
            n += 1;
        }
    }

    fn into_measurements(self) -> Vec<MeasurementRecord> {
        self.order
            .iter()
            .filter_map(|label| self.by_label.get(label).cloned())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluate_tree;

    /// 金样：两间房外墙 8×6m + 一道内墙，中心线合计
    /// 外墙周长 28 + 内墙 5.76 = 33.76m，墙厚 240，层高 3.0，
    /// 一门 900×2100、一窗 1500×1500。
    fn gold_input() -> AutoTakeoffInput {
        AutoTakeoffInput {
            params: AutoTakeoffParams {
                drawing_id: "D01".into(),
                storey_height_m: 3.0,
                default_wall_thickness_m: 0.24,
                ..AutoTakeoffParams::default()
            },
            // 外墙四段 8+8+6+6=28，内墙 5.76；中心线长只计一次
            walls: vec![
                AutoWallInput::new(8.0, 0.24),
                AutoWallInput::new(8.0, 0.24),
                AutoWallInput::new(6.0, 0.24),
                AutoWallInput::new(6.0, 0.24),
                AutoWallInput::new(5.76, 0.24),
            ],
            door_windows: vec![
                AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1),
                AutoDoorWindowInput::new(DoorWindowKind::Window, 1.5, 1.5, 1),
            ],
            ..AutoTakeoffInput::default()
        }
    }

    fn item_rows<'a>(rows: &'a [CalcRow], unit: &str) -> Vec<&'a CalcRow> {
        rows.iter()
            .filter(|r| r.kind == RowKind::Item && r.unit == unit)
            .collect()
    }

    fn eval_of(doc: &ProjectDoc, row: &CalcRow) -> f64 {
        let idx = doc
            .rows
            .iter()
            .position(|r| r == row)
            .expect("行应在 doc 中");
        evaluate_tree(doc)[idx]
            .subtotal
            .clone()
            .expect("公式应可求值")
    }

    #[test]
    fn gold_wall_volume_door_window_counts() {
        let mut doc = ProjectDoc::default();
        doc.rows.clear(); // 去掉默认示例行，只验生成行
        let out = apply_auto_takeoff(&mut doc, &gold_input()).unwrap();

        // 墙体积 = (33.76×3.0-0.9×2.1-1.5×1.5)×0.24 = 23.3136 ≈ 23.31
        assert!(
            (out.wall_volume_m3 - 23.3136).abs() < 0.01,
            "{}",
            out.wall_volume_m3
        );
        let wall_rows: Vec<&CalcRow> = item_rows(&doc.rows, "m³")
            .into_iter()
            .filter(|r| r.name.contains("砌体墙"))
            .collect();
        assert_eq!(wall_rows.len(), 1, "240厚墙只应一行，不得双入口重复");
        let v = eval_of(&doc, wall_rows[0]);
        assert!((v - 23.31).abs() <= 0.01, "墙体积 {v} 应为 23.31±0.01");
        // 体积/抹灰公式下限 0 不改变金样值
        assert!(
            wall_rows[0].formula.starts_with("MAX(0,"),
            "{}",
            wall_rows[0].formula
        );

        // 无图层总长双倍：中心线量测 = 33.76，不是双线翻倍的 67.52
        let len_meas = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("墙中心线长"))
            .expect("应有墙中心线量测");
        assert!(
            (len_meas.raw_value - 33.76).abs() < 1e-9,
            "{}",
            len_meas.raw_value
        );
        // 洞口量测 = 1.89+2.25 = 4.14，只扣一次
        let opening = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("洞口面积"))
            .expect("应有洞口扣减量测");
        assert!(
            (opening.raw_value - 4.14).abs() < 1e-9,
            "{}",
            opening.raw_value
        );
        assert_eq!(wall_rows[0].formula.matches(&opening.id).count(), 1);

        // 门 1 樘、窗 1 樘，每规格一行、单位樘、公式=个数
        let dw_rows = item_rows(&doc.rows, "樘");
        assert_eq!(dw_rows.len(), 2);
        let door = dw_rows.iter().find(|r| r.name == "门 900×2100").unwrap();
        let window = dw_rows.iter().find(|r| r.name == "窗 1500×1500").unwrap();
        assert_eq!(eval_of(&doc, door), 1.0);
        assert_eq!(eval_of(&doc, window), 1.0);
        assert_eq!(out.door_count, 1);
        assert_eq!(out.window_count, 1);

        // 抹灰 m² 与体积行分开：(33.76×3-4.14)×2 = 194.28
        let plaster: Vec<&CalcRow> = item_rows(&doc.rows, "m²")
            .into_iter()
            .filter(|r| r.name.contains("抹灰"))
            .collect();
        assert_eq!(plaster.len(), 1);
        assert!(
            plaster[0].formula.starts_with("MAX(0,"),
            "{}",
            plaster[0].formula
        );
        assert!((eval_of(&doc, plaster[0]) - 194.28).abs() < 0.01);

        // 全部生成行带统一标记
        assert!(doc.rows.iter().all(|r| r.note.contains(AUTO_TAKEOFF_MARK)));
    }

    #[test]
    fn auto_rows_location_from_scope_floor_and_room() {
        // beta.7 部位带入：分幅名（去内部哈希）·楼层；逐间子行
        // 部位为房间名；分幅/楼层皆无时留空不臆造
        let mut input = gold_input();
        input.params.scope_tag = "平面图幅1#697b92d9".into();
        input.params.floor = "一层".into();
        input.rooms = vec![AutoRoomInput::new("客厅", 24.0, 20.0)];
        let out = build_auto_takeoff(&input, &[]).unwrap();
        let wall = out
            .rows
            .iter()
            .find(|r| r.kind == RowKind::Item && r.name.contains("砌体墙"))
            .expect("应有砌体墙行");
        assert_eq!(wall.location, "平面图幅1·一层");
        let room_detail = out
            .rows
            .iter()
            .find(|r| r.name == "客厅地面")
            .expect("应有逐间子行");
        assert_eq!(room_detail.location, "客厅", "逐间子行部位为房间名");
        let room_summary = out
            .rows
            .iter()
            .find(|r| r.name == "地面汇总")
            .expect("应有地面汇总行");
        assert_eq!(room_summary.location, "平面图幅1·一层");
        assert!(
            out.rows
                .iter()
                .filter(|r| r.kind == RowKind::Group)
                .all(|r| r.location.is_empty()),
            "分组行不填部位"
        );

        // 只有楼层：部位=楼层；只有分幅且与楼层同名：不重复并列
        let mut input = gold_input();
        input.params.floor = "二层".into();
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(
            out.rows
                .iter()
                .filter(|r| r.kind == RowKind::Item)
                .all(|r| r.location == "二层")
        );
        let mut input = gold_input();
        input.params.scope_tag = "一层".into();
        input.params.floor = "一层".into();
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(
            out.rows
                .iter()
                .filter(|r| r.kind == RowKind::Item)
                .all(|r| r.location == "一层")
        );

        // 分幅/楼层皆无（金样原样）：部位留空，金标量不变
        let out = build_auto_takeoff(&gold_input(), &[]).unwrap();
        assert!(out.rows.iter().all(|r| r.location.is_empty()));
        assert!(
            (out.wall_volume_m3 - 23.3136).abs() < 0.01,
            "金标 23.31 不变"
        );
    }

    #[test]
    fn gold_regeneration_no_duplicate_rows() {
        let mut doc = ProjectDoc::default();
        // 预置一条人工行，重复生成不得误删
        doc.rows.push(CalcRow::item(
            0,
            Specialty::Civil,
            "",
            "人工行",
            "1",
            "1",
            "项",
            "手工添加",
        ));
        let first = apply_auto_takeoff(&mut doc, &gold_input()).unwrap();
        let rows_after_first = doc.rows.len();
        let meas_after_first = doc.measurements.len();
        assert_eq!(first.removed_old_rows, 0);

        let second = apply_auto_takeoff(&mut doc, &gold_input()).unwrap();
        assert_eq!(doc.rows.len(), rows_after_first, "二次生成行数不变");
        assert_eq!(
            doc.measurements.len(),
            meas_after_first,
            "量测 upsert 不堆叠"
        );
        assert!(second.removed_old_rows > 0, "旧自动行应被清掉再生成");
        assert_eq!(
            item_rows(&doc.rows, "m³")
                .iter()
                .filter(|r| r.name.contains("砌体墙"))
                .count(),
            1,
            "无重复墙体积行"
        );
        assert!(doc.rows.iter().any(|r| r.name == "人工行"));
    }

    #[test]
    fn wall_thickness_grouping_two_rows() {
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(10.0, 0.24),
            AutoWallInput::new(5.0, 0.12),
            AutoWallInput::new(3.0, 0.12),
        ];
        input.door_windows = vec![
            // 门在 120 内墙上：洞口只扣 120 组
            AutoDoorWindowInput {
                wall_thickness_m: Some(0.12),
                ..AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
            },
        ];
        let mut doc = ProjectDoc::default();
        apply_auto_takeoff(&mut doc, &input).unwrap();
        let wall_rows: Vec<&CalcRow> = item_rows(&doc.rows, "m³")
            .into_iter()
            .filter(|r| r.name.contains("砌体墙"))
            .collect();
        assert_eq!(wall_rows.len(), 2, "240 与 120 应分两行");
        let r240 = wall_rows.iter().find(|r| r.name.contains("240")).unwrap();
        let r120 = wall_rows.iter().find(|r| r.name.contains("120")).unwrap();
        // 240: 10×3×0.24=7.2（无洞口）；120: (8×3-1.89)×0.12=2.6532
        assert!((eval_of(&doc, r240) - 7.2).abs() < 0.01);
        assert!((eval_of(&doc, r120) - 2.6532).abs() < 0.01);
    }

    #[test]
    fn clear_legacy_marks_keeps_manual_and_locked() {
        let mk = |name: &str, note: &str| {
            CalcRow::item(1, Specialty::Civil, "", name, "1", "1", "m³", note)
        };
        let mut manual = mk("旧几何人工覆盖行", "[几何识别] 来源图纸 D01 墙");
        manual.mark_manual_override("按现场签证");
        let mut locked = mk("旧构件锁定行", "[自动生成:构件汇总] 墙");
        locked.locked = true;
        let mut rows = vec![
            mk("旧几何行", "[几何识别] 来源图纸 D01 墙"),
            mk("旧几何他图行", "[几何识别] 来源图纸 D02 墙"),
            mk("旧构件行", "[自动生成:构件汇总] 墙砌筑"),
            mk("新自动行", "[自动算量] 来源图纸 D01；墙"),
            mk("人工行", "手工添加"),
            manual,
            locked,
        ];
        let res = clear_auto_takeoff_rows(&mut rows, "D01");
        // 清：旧几何 D01、旧构件、新自动 D01；留：他图几何、人工行、
        // 人工覆盖、锁定
        assert_eq!(res.removed, 3);
        assert_eq!(res.retained_manual, 2);
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["旧几何他图行", "人工行", "旧几何人工覆盖行", "旧构件锁定行"]
        );
        // 全清模式连他图旧行一起清，人工覆盖/锁定仍保留
        let res2 = clear_all_auto_takeoff_rows(&mut rows);
        assert_eq!(res2.removed, 1);
        assert_eq!(rows.len(), 3);
        assert!(
            rows.iter()
                .all(|r| !is_auto_takeoff_row(r) || r.requires_manual_confirm())
        );
    }

    #[test]
    fn apply_clears_legacy_rows_no_double_count() {
        // 双入口遗留：旧几何+旧构件各一份墙行，apply 后只剩新入口一份
        let mut doc = ProjectDoc::default();
        for (name, note) in [
            ("墙体砌筑体积（几何识别5段）", "[几何识别] 来源图纸 D01 墙"),
            ("墙体砌筑体积", "[自动生成:构件汇总] 墙砌筑按 m³"),
        ] {
            doc.rows.push(CalcRow::item(
                1,
                Specialty::Civil,
                "",
                name,
                "23.31",
                "1",
                "m³",
                note,
            ));
        }
        let out = apply_auto_takeoff(&mut doc, &gold_input()).unwrap();
        assert_eq!(out.removed_old_rows, 2);
        assert_eq!(
            item_rows(&doc.rows, "m³")
                .iter()
                .filter(|r| r.name.contains("砌体墙"))
                .count(),
            1
        );
        assert!(
            doc.rows
                .iter()
                .all(|r| !r.note.contains(LEGACY_GEO_MARK)
                    && !r.note.contains(LEGACY_COMPONENT_MARK))
        );
    }

    #[test]
    fn column_beam_room_rows() {
        let mut input = gold_input();
        input.columns = vec![AutoColumnInput::new(0.16, 4)]; // 400×400×4
        input.beams = vec![AutoBeamInput {
            count: 2,
            ..AutoBeamInput::new(6.0, 0.25, 0.5)
        }];
        input.rooms = vec![AutoRoomInput {
            door_width_total_m: 0.9,
            opening_area_m2: 1.89,
            ..AutoRoomInput::new("客厅", 24.0, 20.0)
        }];
        let mut doc = ProjectDoc::default();
        apply_auto_takeoff(&mut doc, &input).unwrap();

        let col = doc
            .rows
            .iter()
            .find(|r| r.name.contains("柱混凝土体积"))
            .unwrap();
        assert_eq!(col.unit, "m³");
        assert!((eval_of(&doc, col) - 0.16 * 4.0 * 3.0).abs() < 0.01); // 1.92

        let beam = doc
            .rows
            .iter()
            .find(|r| r.name.contains("梁混凝土体积"))
            .unwrap();
        assert_eq!(beam.unit, "m³");
        assert!((eval_of(&doc, beam) - 12.0 * 0.25 * 0.5).abs() < 0.01); // 1.5

        // 房间地面 24 / 踢脚 (20-0.9)×0.1=1.91 / 墙面 20×3-1.89=58.11
        for (name, expect) in [
            ("客厅地面", 24.0),
            ("客厅踢脚线", 1.91),
            ("客厅墙面", 58.11),
        ] {
            let row = doc.rows.iter().find(|r| r.name == name).unwrap();
            assert_eq!(row.unit, "m²", "{name}");
            assert!(
                (eval_of(&doc, row) - expect).abs() < 0.01,
                "{name} {} != {expect}",
                eval_of(&doc, row)
            );
            assert!(row.note.contains(AUTO_TAKEOFF_MARK), "{name} 应带统一标记");
        }
    }

    #[test]
    fn param_expr_linkage_and_invalid_input_keeps_doc() {
        let mut input = gold_input();
        input.params.storey_height_expr = Some("层高".into());
        input.params.default_wall_thickness_expr = Some("墙厚".into());
        let out = build_auto_takeoff(&input, &[]).unwrap();
        let wall = out.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!(wall.formula.contains("层高[层高]"), "{}", wall.formula);
        assert!(wall.formula.contains("墙厚[墙厚240]"), "{}", wall.formula);

        // 无效输入报错且不改 doc（不清旧行）
        let mut doc = ProjectDoc::default();
        apply_auto_takeoff(&mut doc, &gold_input()).unwrap();
        let before = doc.rows.len();
        let mut bad = gold_input();
        bad.walls[0].centerline_length_m = -1.0;
        assert!(apply_auto_takeoff(&mut doc, &bad).is_err());
        assert_eq!(doc.rows.len(), before);
        // 全空输入报错
        assert!(build_auto_takeoff(&AutoTakeoffInput::default(), &[]).is_err());
    }

    #[test]
    fn precomputed_deductions_in_formula_no_double_count() {
        let mut input = gold_input();
        // 上游已算：洞口扣减体积 = 洞口面积 4.14×0.24 = 0.9936，柱重叠 0.1
        input.walls[0].opening_deduction_m3 = 0.9936;
        input.walls[0].column_overlap_deduction_m3 = 0.1;
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        // 33.76×3×0.24 − 0.9936 − 0.1 = 23.2136（= 金样 23.3136 − 柱重叠，
        // 洞口只扣一次、未再扣洞口面积×墙厚）
        assert!(
            (out.wall_volume_m3 - 23.2136).abs() < 0.01,
            "{}",
            out.wall_volume_m3
        );
        let wall = doc.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!(
            wall.formula.contains("-0.9936[扣门窗洞口体积]"),
            "{}",
            wall.formula
        );
        assert!(
            wall.formula.contains("-0.1[扣柱重叠体积]"),
            "{}",
            wall.formula
        );
        assert!(wall.note.contains("已扣门窗洞口体积"));
        assert!(wall.note.contains("已扣墙柱重叠体积"));
        assert!((eval_of(&doc, wall) - 23.2136).abs() < 0.01);
        // 体积公式不再引用洞口面积量测；抹灰仍按面积扣（194.28 不变）
        let opening = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("洞口面积"))
            .unwrap();
        assert_eq!(wall.formula.matches(&opening.id).count(), 0, "体积防双扣");
        let plaster = doc
            .rows
            .iter()
            .find(|r| r.kind == RowKind::Item && r.name.contains("抹灰"))
            .unwrap();
        assert_eq!(plaster.formula.matches(&opening.id).count(), 1);
        assert!((eval_of(&doc, plaster) - 194.28).abs() < 0.01);

        // 只给柱重叠扣减：洞口仍按面积扣，柱重叠明示扣
        let mut input = gold_input();
        input.walls[0].column_overlap_deduction_m3 = 0.1;
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!((out.wall_volume_m3 - 23.2136).abs() < 0.01);
        let wall = out.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!(wall.formula.contains("[扣门窗洞口]"), "{}", wall.formula);
        assert!(wall.formula.contains("-0.1[扣柱重叠体积]"));

        // 负扣减报错
        let mut bad = gold_input();
        bad.walls[0].opening_deduction_m3 = -0.1;
        assert!(build_auto_takeoff(&bad, &[]).is_err());
        let mut bad = gold_input();
        bad.walls[0].column_overlap_deduction_m3 = f64::NAN;
        assert!(build_auto_takeoff(&bad, &[]).is_err());
    }

    #[test]
    fn spec_code_in_row_name_grouping_and_size_from_code() {
        let mut input = gold_input();
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1).with_spec_code("M0921"),
            // 同规格不同编号（防火门）分行
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 2).with_spec_code("FM0921"),
            // 宽高未量到（0）：按编号 C1515 推算 1500×1500
            AutoDoorWindowInput::new(DoorWindowKind::Window, 0.0, 0.0, 1).with_spec_code("C1515"),
            // 编号与规格不一致：按输入规格计 + warnings 明示
            AutoDoorWindowInput::new(DoorWindowKind::Window, 1.8, 1.5, 1).with_spec_code("C1515"),
        ];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert_eq!(out.door_count, 3);
        assert_eq!(out.window_count, 2);
        let dw_rows = item_rows(&doc.rows, "樘");
        let names: Vec<&str> = dw_rows.iter().map(|r| r.name.as_str()).collect();
        assert!(names.contains(&"门 M0921 900×2100"), "{names:?}");
        assert!(names.contains(&"门 FM0921 900×2100"), "{names:?}");
        assert!(names.contains(&"窗 C1515 1500×1500"), "{names:?}");
        assert!(names.contains(&"窗 C1515 1800×1500"), "{names:?}");
        let fm = dw_rows
            .iter()
            .find(|r| r.name == "门 FM0921 900×2100")
            .unwrap();
        assert_eq!(eval_of(&doc, fm), 2.0);
        assert!(fm.item_feature.contains("编号FM0921"));
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("C1515") && w.contains("不一致")),
            "{:?}",
            out.warnings
        );
    }

    #[test]
    fn missing_params_marked_pending_not_silent_default() {
        // 墙段未给墙厚 + 无层高/墙厚参数表达式：默认值可用但必须明示待补
        let mut input = gold_input();
        for w in &mut input.walls {
            w.thickness_m = None;
        }
        let out = build_auto_takeoff(&input, &[]).unwrap();
        let wall = out.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!(wall.note.contains("待补参数：层高"), "{}", wall.note);
        assert!(wall.note.contains("待补参数：墙厚"), "{}", wall.note);
        assert!(wall.item_feature.contains("待补参数"));
        let plaster = out
            .rows
            .iter()
            .find(|r| r.kind == RowKind::Item && r.name.contains("抹灰"))
            .unwrap();
        assert!(plaster.note.contains("待补参数"));
        assert_eq!(
            out.warnings
                .iter()
                .filter(|w| w.contains("待补参数"))
                .count(),
            2,
            "{:?}",
            out.warnings
        );
        // 金样口径不变：默认层高 3.0/墙厚 0.24 仍算出 23.3136
        assert!((out.wall_volume_m3 - 23.3136).abs() < 0.01);

        // 参数齐全（给了表达式）：不标待补
        let mut input = gold_input();
        for w in &mut input.walls {
            w.thickness_m = None;
        }
        input.params.storey_height_expr = Some("层高".into());
        input.params.default_wall_thickness_expr = Some("墙厚".into());
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(
            out.rows.iter().all(|r| !r.note.contains("待补参数")),
            "{:?}",
            out.rows.iter().map(|r| &r.note).collect::<Vec<_>>()
        );
        assert!(out.warnings.iter().all(|w| !w.contains("待补参数")));

        // 实测墙厚组不因墙厚参数缺失被标（只标层高）
        let out = build_auto_takeoff(&gold_input(), &[]).unwrap();
        let wall = out.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!(wall.note.contains("待补参数：层高"));
        assert!(!wall.note.contains("待补参数：墙厚"), "{}", wall.note);
    }

    #[test]
    fn opening_capped_by_gross_spills_to_other_group() {
        // 240 组毛墙面 2×3=6m²，洞口 3×3=9m² 超额 3m² 分摊 120 组
        // （毛墙面 10×3=30m²）：240 组封顶净量 0，120 组扣 3m²
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(2.0, 0.24),
            AutoWallInput::new(10.0, 0.12),
        ];
        input.door_windows = vec![AutoDoorWindowInput {
            wall_thickness_m: Some(0.24),
            ..AutoDoorWindowInput::new(DoorWindowKind::Window, 3.0, 3.0, 1)
        }];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        // 体积：240 组 MAX(0,(6-6)×0.24)=0；120 组 (30-3)×0.12=3.24
        assert!(
            (out.wall_volume_m3 - 3.24).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        let wall240 = doc
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙") && r.name.contains("240"))
            .unwrap();
        let wall120 = doc
            .rows
            .iter()
            .find(|r| r.name.contains("砌体墙") && r.name.contains("120"))
            .unwrap();
        assert!(wall240.formula.starts_with("MAX(0,"), "{}", wall240.formula);
        assert_eq!(eval_of(&doc, wall240), 0.0);
        assert!((eval_of(&doc, wall120) - 3.24).abs() < 1e-9);
        assert!(wall240.note.contains("封顶"), "{}", wall240.note);
        assert!(wall120.note.contains("分摊"), "{}", wall120.note);
        // 抹灰：240 组 0，120 组 (30-3)×2=54，公式同为 MAX(0,...)
        let plaster240 = doc
            .rows
            .iter()
            .find(|r| r.name.contains("抹灰") && r.name.contains("240"))
            .unwrap();
        let plaster120 = doc
            .rows
            .iter()
            .find(|r| r.name.contains("抹灰") && r.name.contains("120"))
            .unwrap();
        assert!(
            plaster240.formula.starts_with("MAX(0,"),
            "{}",
            plaster240.formula
        );
        assert_eq!(eval_of(&doc, plaster240), 0.0);
        assert!((eval_of(&doc, plaster120) - 54.0).abs() < 1e-9);
        // 洞口量测记实际扣减：240 组 6、120 组 3，合计仍为 9 不丢不重
        let openings: Vec<f64> = doc
            .measurements
            .iter()
            .filter(|m| m.label.contains("洞口面积"))
            .map(|m| m.raw_value)
            .collect();
        assert_eq!(openings.len(), 2, "{openings:?}");
        assert!((openings.iter().sum::<f64>() - 9.0).abs() < 1e-9);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("封顶") && w.contains("分摊")),
            "{:?}",
            out.warnings
        );
    }

    #[test]
    fn opening_excess_spills_proportionally_to_remaining_gross() {
        // 240 组毛 6、洞口 9 超额 3；120 组剩余毛 30、100 组剩余毛 10，
        // 按剩余毛墙面比例分摊 2.25 / 0.75
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(2.0, 0.24),
            AutoWallInput::new(10.0, 0.12),
            AutoWallInput::new(10.0 / 3.0, 0.10),
        ];
        input.door_windows = vec![AutoDoorWindowInput {
            wall_thickness_m: Some(0.24),
            ..AutoDoorWindowInput::new(DoorWindowKind::Window, 3.0, 3.0, 1)
        }];
        let out = build_auto_takeoff(&input, &[]).unwrap();
        let opening_of = |t: i64| {
            out.measurements
                .iter()
                .find(|m| m.label.contains(&format!("{t}厚墙")))
                .map(|m| m.raw_value)
                .unwrap_or(0.0)
        };
        assert!((opening_of(240) - 6.0).abs() < 1e-3);
        assert!((opening_of(120) - 2.25).abs() < 1e-9, "{}", opening_of(120));
        assert!((opening_of(100) - 0.75).abs() < 1e-9, "{}", opening_of(100));
    }

    #[test]
    fn opening_still_excess_after_spill_warns_and_not_deducted() {
        // 单组毛墙面 6m²、洞口 9m²：封顶扣 6，剩余 3 警告未扣
        let mut input = gold_input();
        input.walls = vec![AutoWallInput::new(2.0, 0.24)];
        input.door_windows = vec![AutoDoorWindowInput::new(
            DoorWindowKind::Window,
            3.0,
            3.0,
            1,
        )];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert_eq!(out.wall_volume_m3, 0.0);
        let wall = doc.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert_eq!(eval_of(&doc, wall), 0.0);
        let plaster = doc
            .rows
            .iter()
            .find(|r| r.kind == RowKind::Item && r.name.contains("抹灰"))
            .unwrap();
        assert_eq!(eval_of(&doc, plaster), 0.0);
        let opening = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("洞口面积"))
            .unwrap();
        assert!(
            (opening.raw_value - 6.0).abs() < 1e-3,
            "{}",
            opening.raw_value
        );
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("未扣减") && w.contains("3.000")),
            "{:?}",
            out.warnings
        );

        // 已算洞口扣减体积超毛体积：公式 MAX(0,...) 下限 0、预览 0
        let mut input = gold_input();
        input.walls = vec![AutoWallInput::new(2.0, 0.24).with_opening_deduction_m3(10.0)];
        input.door_windows = vec![];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert_eq!(out.wall_volume_m3, 0.0);
        let wall = doc.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!(wall.formula.starts_with("MAX(0,"), "{}", wall.formula);
        assert_eq!(eval_of(&doc, wall), 0.0);
        assert!(
            out.warnings.iter().any(|w| w.contains("超额部分未扣")),
            "{:?}",
            out.warnings
        );
    }

    #[test]
    fn wall_thickness_snap_common_and_far_retained() {
        // 归并口径：270→250、320→300、220/150 等距取小→200/120；
        // 335 远离常用厚保留；240 恰常用无说明
        for (raw, group) in [(270, 250), (320, 300), (220, 200), (150, 120), (335, 335)] {
            let norm = normalize_wall_thickness_mm(raw);
            assert_eq!(norm.group_mm, group, "{raw}");
            assert!(
                norm.note.as_deref().is_some_and(|n| n.contains("待核对")),
                "{raw}: {:?}",
                norm.note
            );
        }
        assert!(normalize_wall_thickness_mm(240).note.is_none());
        assert!(normalize_wall_thickness_mm(270).snapped);
        assert!(!normalize_wall_thickness_mm(335).snapped);

        // 分组：270 与 250 同组（中心线合计），320→300 组，335 保留组；
        // 门所在墙厚 270 的洞口扣到归并的 250 组
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(10.0, 0.27),
            AutoWallInput::new(5.0, 0.25),
            AutoWallInput::new(10.0, 0.32),
            AutoWallInput::new(4.0, 0.335),
        ];
        input.door_windows = vec![AutoDoorWindowInput {
            wall_thickness_m: Some(0.27),
            ..AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
        }];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        let wall_rows: Vec<&CalcRow> = item_rows(&doc.rows, "m³")
            .into_iter()
            .filter(|r| r.name.contains("砌体墙"))
            .collect();
        assert_eq!(
            wall_rows.len(),
            3,
            "{:?}",
            wall_rows.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        let r250 = wall_rows.iter().find(|r| r.name.contains("250")).unwrap();
        // (15×3-1.89)×0.25 = 10.7775
        assert!(
            (eval_of(&doc, r250) - 10.7775).abs() < 1e-3,
            "{} = {}",
            r250.formula,
            eval_of(&doc, r250)
        );
        assert!(
            r250.note.contains("墙厚270mm归并最近常用厚250mm"),
            "{}",
            r250.note
        );
        assert!(r250.item_feature.contains("待核对"));
        let r300 = wall_rows.iter().find(|r| r.name.contains("300")).unwrap();
        assert!((eval_of(&doc, r300) - 9.0).abs() < 1e-9); // 10×3×0.30
        assert!(
            r300.note.contains("320mm归并最近常用厚300mm"),
            "{}",
            r300.note
        );
        let r335 = wall_rows.iter().find(|r| r.name.contains("335")).unwrap();
        assert!(r335.note.contains("保留原厚分组，待核对"), "{}", r335.note);
        // warnings 同步待核对（同映射只警告一次）
        assert_eq!(
            out.warnings
                .iter()
                .filter(|w| w.contains("270mm归并"))
                .count(),
            1,
            "{:?}",
            out.warnings
        );
        assert!(out.warnings.iter().any(|w| w.contains("335mm远离常用厚")));
    }

    #[test]
    fn door_window_width_snap_50mm_with_original_note() {
        for (raw, spec) in [(731, 750), (975, 1000), (981, 1000), (724, 700), (900, 900)] {
            assert_eq!(normalize_door_window_width_mm(raw), spec, "{raw}");
        }
        // 单樘洞口面积同口径按归并宽：0.75×2.1=1.575
        let dw = AutoDoorWindowInput::new(DoorWindowKind::Door, 0.731, 2.1, 1);
        assert!((dw.opening_area_each_m2() - 1.575).abs() < 1e-9);
        let mut input = gold_input();
        input.walls = vec![AutoWallInput::new(20.0, 0.24)];
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.731, 2.1, 1),
            AutoDoorWindowInput::new(DoorWindowKind::Window, 0.975, 1.5, 1),
            AutoDoorWindowInput::new(DoorWindowKind::Window, 0.981, 1.5, 1),
        ];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &input).unwrap();
        let dw_rows = item_rows(&doc.rows, "樘");
        assert_eq!(
            dw_rows.len(),
            2,
            "{:?}",
            dw_rows.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        let door = dw_rows.iter().find(|r| r.name == "门 750×2100").unwrap();
        assert!(door.note.contains("原宽731mm归并750mm"), "{}", door.note);
        assert!(door.item_feature.contains("原宽731mm"));
        // 975/981 同归 1000 规格合并一行 2 樘，备注两个原宽
        let window = dw_rows.iter().find(|r| r.name == "窗 1000×1500").unwrap();
        assert_eq!(eval_of(&doc, window), 2.0);
        assert!(
            window.note.contains("原宽975mm、981mm归并1000mm"),
            "{}",
            window.note
        );
        // 洞口面积按归并宽：0.75×2.1 + 1.0×1.5×2 = 4.575
        let opening = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("洞口面积"))
            .unwrap();
        assert!(
            (opening.raw_value - 4.575).abs() < 1e-9,
            "{}",
            opening.raw_value
        );
    }

    #[test]
    fn new_fields_serde_default_compat() {
        // 旧 JSON 无新字段：扣减默认 0、编号默认 None
        let wall: AutoWallInput =
            serde_json::from_str(r#"{"centerline_length_m":8.0,"thickness_m":0.24}"#).unwrap();
        assert_eq!(wall.opening_deduction_m3, 0.0);
        assert_eq!(wall.column_overlap_deduction_m3, 0.0);
        let dw: AutoDoorWindowInput =
            serde_json::from_str(r#"{"kind":"Door","width_m":0.9,"height_m":2.1,"count":1}"#)
                .unwrap();
        assert_eq!(dw.spec_code, None);
        let params: AutoTakeoffParams = serde_json::from_str(
            r#"{"drawing_id":"D01","storey_height_m":3.0,"default_wall_thickness_m":0.24,"skirting_height_m":0.1}"#,
        )
        .unwrap();
        assert!(params.storey_height_needs_parameter());
        assert!(params.default_wall_thickness_needs_parameter());
        // beta.29 新字段旧 JSON 默认：tag 空、件数 1、井道阈值 2m²、
        // 墙材质砌体、房间未勾回
        assert_eq!(params.scope_tag, "");
        assert_eq!(params.floor_count, 1);
        assert_eq!(params.shaft_area_threshold_m2, 2.0);
        assert_eq!(wall.material, WallMaterial::Masonry);
        let room: AutoRoomInput =
            serde_json::from_str(r#"{"name":"客厅","area_m2":20.0,"perimeter_m":18.0}"#).unwrap();
        assert!(!room.force_decoration);
    }

    #[test]
    fn openings_deduct_by_mounted_thickness_unmounted_not_deducted() {
        // 240 外墙 20m、120 内墙 10m，层高 3m：
        // 门挂 120 墙（1.89m² 只扣 120 组）、窗挂 240 墙（2.25m²
        // 只扣 240 组）、未挂载外窗 3×1.5=4.5m² 不扣任何组
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(20.0, 0.24),
            AutoWallInput::new(10.0, 0.12),
        ];
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
                .with_mounted_wall_thickness(0.12),
            AutoDoorWindowInput::new(DoorWindowKind::Window, 1.5, 1.5, 1)
                .with_mounted_wall_thickness(0.24),
            AutoDoorWindowInput::new(DoorWindowKind::Window, 3.0, 1.5, 1).mark_unmounted(),
        ];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        // 体积：240 组 (60-2.25)×0.24=13.86；120 组 (30-1.89)×0.12=3.3732
        // 未挂载外窗 4.5m² 若误扣任一组都会改变此值
        assert!(
            (out.wall_volume_m3 - (13.86 + 3.3732)).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        // 抹灰：240 组 (60-2.25)×2=115.5；120 组 (30-1.89)×2=56.22
        let plaster = |t: &str| {
            let row = doc
                .rows
                .iter()
                .find(|r| r.name.contains("抹灰") && r.name.contains(t))
                .unwrap();
            eval_of(&doc, row)
        };
        assert!((plaster("240") - 115.5).abs() < 1e-9);
        assert!((plaster("120") - 56.22).abs() < 1e-9);
        // 未挂载窗仍按樘计数（窗共 2 樘）并警告/行备注明示
        assert_eq!(out.window_count, 2);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("未挂载门窗 1 樘") && w.contains("不扣墙体积/抹灰")),
            "{:?}",
            out.warnings
        );
        let win_row = doc.rows.iter().find(|r| r.name == "窗 3000×1500").unwrap();
        assert!(win_row.note.contains("未挂载 1 樘"), "{}", win_row.note);
        assert_eq!(eval_of(&doc, win_row), 1.0);
        // 洞口量测只有挂载两组，未挂载面积不进扣减量测
        let opening_total: f64 = doc
            .measurements
            .iter()
            .filter(|m| m.label.contains("洞口面积"))
            .map(|m| m.raw_value)
            .sum();
        assert!(
            (opening_total - (1.89 + 2.25)).abs() < 1e-9,
            "{opening_total}"
        );

        // 挂载墙厚无对应墙组：不串扣其他组
        let mut input = gold_input();
        input.walls = vec![AutoWallInput::new(20.0, 0.24)];
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
                .with_mounted_wall_thickness(0.12),
        ];
        let out = build_auto_takeoff(&input, &[]).unwrap();
        // 240 组毛体积 20×3×0.24=14.4，120 挂载门洞不串扣
        assert!(
            (out.wall_volume_m3 - 14.4).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("挂载墙厚 120mm") && w.contains("未扣")),
            "{:?}",
            out.warnings
        );
        // 旧 JSON 无 unmounted 字段默认 false（未指明口径不变）
        let dw: AutoDoorWindowInput =
            serde_json::from_str(r#"{"kind":"Window","width_m":1.5,"height_m":1.5,"count":1}"#)
                .unwrap();
        assert!(!dw.unmounted);
    }

    #[test]
    fn room_coverage_warning_and_name_noise_in_takeoff() {
        let mut input = gold_input();
        input.rooms = vec![
            AutoRoomInput::new("客厅", 25.0, 20.0),
            AutoRoomInput::new("FM1", 10.0, 13.0),
            AutoRoomInput::new("S", 1.33, 5.5),
        ];
        input.estimated_building_area_m2 = Some(100.0);
        let out = build_auto_takeoff(&input, &[]).unwrap();
        // 覆盖率 (25+10+1.33)/100=36.3% <60% 警告，数据层可读
        let coverage = out.room_coverage.expect("应有覆盖率自检");
        assert!((coverage.coverage_ratio.unwrap() - 0.3633).abs() < 1e-9);
        assert!(coverage.warning.is_some());
        assert!(
            out.warnings.iter().any(|w| w.contains("房间覆盖率自检")),
            "{:?}",
            out.warnings
        );
        // 噪声房名改「房间N」生成，不出现 FM1 房间行；
        // 「S」净面积 1.33m² < 井道阈值 2m²，按井道跳过不生成（A6）
        assert!(out.rows.iter().any(|r| r.name == "房间2地面"));
        assert!(!out.rows.iter().any(|r| r.name == "房间3地面"));
        assert!(!out.rows.iter().any(|r| r.name.starts_with("FM1")));
        assert_eq!(out.skipped_shaft_rooms, ["S"]);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("「S」") && w.contains("井道")),
            "{:?}",
            out.warnings
        );
        assert!(
            out.warnings
                .iter()
                .filter(|w| w.contains("编号噪声"))
                .count()
                == 1,
            "{:?}",
            out.warnings
        );
        // 覆盖率达标不警告；无估算不自检
        input.estimated_building_area_m2 = Some(50.0);
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(out.room_coverage.unwrap().warning.is_none());
        input.estimated_building_area_m2 = None;
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(out.room_coverage.is_none());
    }
    #[test]
    fn two_scope_tags_coexist_regenerate_only_own_tag() {
        // 同图 D01 两幅连续生成：tag 不同互不覆盖（A2）
        let scoped = |tag: &str, wall_len: f64| {
            let mut input = gold_input();
            input.params.scope_tag = tag.into();
            input.params.floor = tag.into();
            input.walls = vec![AutoWallInput::new(wall_len, 0.24)];
            input.door_windows = vec![];
            input
        };
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &scoped("一层", 10.0)).unwrap();
        let out_b = apply_auto_takeoff(&mut doc, &scoped("二层", 8.0)).unwrap();
        assert_eq!(out_b.removed_old_rows, 0, "生成二层不得删一层行");
        // 每幅一个根分部，分部名带 tag
        let roots: Vec<&str> = doc
            .rows
            .iter()
            .filter(|r| r.level == 0)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(roots, ["自动算量（一层）", "自动算量（二层）"]);
        // 行备注完整标记带 tag；量测标签带 tag、编号仍 D01_M### 格式
        assert!(
            doc.rows
                .iter()
                .all(|r| r.note.contains("来源图纸 D01〔一层〕")
                    || r.note.contains("来源图纸 D01〔二层〕"))
        );
        let meas_a = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("D01〔一层〕"))
            .unwrap()
            .clone();
        let meas_b = doc
            .measurements
            .iter()
            .find(|m| m.label.contains("D01〔二层〕"))
            .unwrap()
            .clone();
        assert_ne!(meas_a.id, meas_b.id);
        for m in [&meas_a, &meas_b] {
            assert!(m.id.starts_with("D01_M"), "{}", m.id);
            assert_eq!(m.drawing_id, "D01");
        }
        assert_eq!(meas_a.raw_value, 10.0);
        assert_eq!(meas_b.raw_value, 8.0);

        // 重生成一层（墙长改 12）：只替换一层行/量测，二层原样保留
        let rows_before = doc.rows.len();
        let out_a2 = apply_auto_takeoff(&mut doc, &scoped("一层", 12.0)).unwrap();
        assert!(out_a2.removed_old_rows > 0);
        assert_eq!(doc.rows.len(), rows_before, "重生成行数不变");
        let meas_a2 = doc.measurements.iter().find(|m| m.id == meas_a.id).unwrap();
        assert_eq!(meas_a2.raw_value, 12.0, "一层量测按标签 upsert 更新");
        let meas_b2 = doc.measurements.iter().find(|m| m.id == meas_b.id).unwrap();
        assert_eq!(meas_b2.raw_value, 8.0, "二层量测不得被一层串改");
        assert_eq!(
            doc.rows
                .iter()
                .filter(|r| r.note.contains("来源图纸 D01〔二层〕"))
                .count(),
            5,
            "二层根+砌体分部+体积+抹灰分部+抹灰五行保留"
        );

        // 无 tag 整图生成不清带 tag 行；带 tag 重生成也不清无 tag 行
        let mut untagged = gold_input();
        untagged.walls = vec![AutoWallInput::new(6.0, 0.24)];
        untagged.door_windows = vec![];
        let out_u = apply_auto_takeoff(&mut doc, &untagged).unwrap();
        assert_eq!(out_u.removed_old_rows, 0, "无 tag 生成不得删带 tag 行");
        assert!(doc.rows.iter().any(|r| r.note == "[自动算量] 来源图纸 D01"
            || r.note.starts_with("[自动算量] 来源图纸 D01；")));
        let out_a3 = apply_auto_takeoff(&mut doc, &scoped("一层", 12.0)).unwrap();
        assert_eq!(
            out_a3.removed_old_rows, 5,
            "只清一层五行（含抹灰分部），无 tag/二层行保留"
        );
        assert!(
            doc.rows
                .iter()
                .any(|r| r.note.starts_with("[自动算量] 来源图纸 D01；"))
        );
        // 标记前缀函数与生成格式一致
        assert_eq!(
            auto_takeoff_mark_prefix("D01", "一层"),
            "[自动算量] 来源图纸 D01〔一层〕"
        );
        assert_eq!(
            auto_takeoff_mark_prefix("D01", ""),
            "[自动算量] 来源图纸 D01"
        );
        // tag 含括号报错（防标记匹配歧义）
        let mut bad = scoped("一〔层〕", 10.0);
        assert!(build_auto_takeoff(&bad, &[]).is_err());
        bad.params.scope_tag = "一层".into();
        bad.params.floor_count = 0;
        assert!(build_auto_takeoff(&bad, &[]).is_err());
    }

    #[test]
    fn floor_count_sets_count_expr_and_preview() {
        // 标准层同型 3 层：明细行件数列 = 3，公式为单层量（A4）
        let mut input = gold_input();
        input.params.scope_tag = "标准层".into();
        input.params.floor = "3F".into();
        input.params.floor_count = 3;
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert_eq!(doc.rows[0].name, "自动算量（标准层·3F·3层同型）");
        assert!(
            doc.rows[0].note.contains("件数列×3"),
            "{}",
            doc.rows[0].note
        );
        for row in doc.rows.iter().filter(|r| r.kind == RowKind::Item) {
            assert_eq!(row.count_expr, "3", "{}", row.name);
            assert!(row.note.contains("件数×3"), "{}: {}", row.name, row.note);
        }
        for row in doc.rows.iter().filter(|r| r.kind == RowKind::Group) {
            assert_eq!(row.count_expr, "", "分组行不设件数：{}", row.name);
        }
        // 求值 = 单层量 ×3：墙体积 23.3136×3、门 1 樘×3
        let wall = doc.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!((eval_of(&doc, wall) - 23.3136 * 3.0).abs() < 0.01);
        let door = doc.rows.iter().find(|r| r.name == "门 900×2100").unwrap();
        assert_eq!(eval_of(&doc, door), 3.0);
        // 预览同步乘件数
        assert!((out.wall_volume_m3 - 23.3136 * 3.0).abs() < 0.01);
        assert_eq!(out.door_count, 3);
        assert_eq!(out.window_count, 3);

        // floor_count=1 保持原样：件数 1、根名旧格式
        let out = build_auto_takeoff(&gold_input(), &[]).unwrap();
        assert_eq!(out.rows[0].name, "自动算量（自动生成）");
        assert!(
            out.rows
                .iter()
                .filter(|r| r.kind == RowKind::Item)
                .all(|r| r.count_expr == "1" && !r.note.contains("件数×"))
        );
    }

    #[test]
    fn concrete_wall_not_in_masonry_unknown_pending() {
        // 砌体 240×10m + 混凝土 200×10m + 未知 240×5m，层高 3m；
        // 门挂 240 墙：同厚砌体/未知两组按中心线长 10:5 分摊洞口
        let mut input = gold_input();
        input.walls = vec![
            AutoWallInput::new(10.0, 0.24),
            AutoWallInput::new(10.0, 0.20).with_material(WallMaterial::Concrete),
            AutoWallInput::new(5.0, 0.24).with_material(WallMaterial::Unknown),
        ];
        input.door_windows = vec![
            AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1)
                .with_mounted_wall_thickness(0.24),
        ];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();

        // 分部齐全且顺序砌体→混凝土→未知→墙体抹灰（C3 独立分部）→门窗
        let sections: Vec<&str> = doc
            .rows
            .iter()
            .filter(|r| r.level == 1)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(
            sections,
            [
                "砌体工程",
                "混凝土墙工程",
                "墙工程（材质待核对）",
                "墙体抹灰工程",
                "门窗工程"
            ]
        );
        let pos = |name: &str| doc.rows.iter().position(|r| r.name == name).unwrap();
        // 混凝土墙体积行在混凝土分部内、不在砌体分部内
        assert!(pos("200厚 混凝土墙") > pos("混凝土墙工程"));
        assert!(pos("200厚 混凝土墙") > pos("240厚 砌体墙"));
        assert!(pos("240厚 墙（材质待核对）") > pos("墙工程（材质待核对）"));
        // 体积：砌体 (30-1.26)×0.24=6.8976；混凝土 30×0.2=6；
        // 未知 (15-0.63)×0.24=3.4488（洞口 1.89 按 10:5 分摊）
        let eval_named = |name: &str| {
            let row = doc.rows.iter().find(|r| r.name == name).unwrap();
            eval_of(&doc, row)
        };
        assert!((eval_named("240厚 砌体墙") - 6.8976).abs() < 1e-3);
        assert!((eval_named("200厚 混凝土墙") - 6.0).abs() < 1e-3);
        assert!((eval_named("240厚 墙（材质待核对）") - 3.4488).abs() < 1e-3);
        // 混凝土抹灰单独行名，未知抹灰标待核对
        assert!(
            doc.rows
                .iter()
                .any(|r| r.name == "200厚 混凝土墙抹灰（双面）")
        );
        assert!(
            doc.rows
                .iter()
                .any(|r| r.name == "240厚 墙面抹灰（材质待核对，双面）")
        );
        // 未知：行备注/特征/warnings 标待核对；混凝土备注明示非砌体
        let unknown = doc
            .rows
            .iter()
            .find(|r| r.name == "240厚 墙（材质待核对）")
            .unwrap();
        assert!(unknown.note.contains("材质待核对"), "{}", unknown.note);
        assert!(unknown.item_feature.contains("材质待核对"));
        let concrete = doc
            .rows
            .iter()
            .find(|r| r.name == "200厚 混凝土墙")
            .unwrap();
        assert!(concrete.note.contains("不计入砌体"), "{}", concrete.note);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("材质未知") && w.contains("不计入砌体/混凝土")),
            "{:?}",
            out.warnings
        );
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("多材质墙组") && w.contains("比例分摊")),
            "{:?}",
            out.warnings
        );
        // 同厚不同材质量测标签不串：砌体/未知 240 中心线量测分开
        let centerlines: Vec<(&str, f64)> = doc
            .measurements
            .iter()
            .filter(|m| m.label.contains("墙中心线长"))
            .map(|m| (m.label.as_str(), m.raw_value))
            .collect();
        assert_eq!(centerlines.len(), 3, "{centerlines:?}");
        assert!(
            centerlines
                .iter()
                .any(|(l, v)| l.contains("（240厚）") && *v == 10.0)
        );
        assert!(
            centerlines
                .iter()
                .any(|(l, v)| l.contains("（材质待核对240厚）") && *v == 5.0)
        );
        assert!(
            centerlines
                .iter()
                .any(|(l, v)| l.contains("（混凝土200厚）") && *v == 10.0)
        );
    }

    #[test]
    fn beta5_shear_wall_group_and_excluded_not_masonry() {
        // 砌体240 + 剪力200 + 混凝土250 + 带排除原因的「砌体」段：
        // 剪力/混凝土同分部只出一个分组行、各自成行；排除段按
        // 待核对计并警告；逐笔段记录带材质标签/依据
        let mut input = gold_input();
        input.door_windows = vec![];
        input.rooms = vec![];
        input.walls = vec![
            AutoWallInput::new(10.0, 0.24),
            AutoWallInput::new(10.0, 0.20)
                .with_material(WallMaterial::ShearWall)
                .with_material_basis("与S-结构参照墙轮廓重合98%→混凝土剪力墙", "")
                .with_segment("W001", Some((0.0, 0.0)), Some((10000.0, 0.0))),
            AutoWallInput::new(10.0, 0.25).with_material(WallMaterial::Concrete),
            AutoWallInput::new(5.0, 0.24).with_material_basis(
                "S-结构参照墙轮廓→混凝土剪力墙",
                "S-结构参照与建筑墙重叠疑重复，默认不勾防双计",
            ),
        ];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        let sections: Vec<&str> = doc
            .rows
            .iter()
            .filter(|r| r.level == 1)
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(
            sections.iter().filter(|n| **n == "混凝土墙工程").count(),
            1,
            "{sections:?}"
        );
        assert!(
            doc.rows
                .iter()
                .any(|r| r.name.contains("200厚 混凝土剪力墙"))
        );
        assert!(doc.rows.iter().any(|r| r.name == "250厚 混凝土墙"));
        // 排除段 240×5m 进待核对行，不并入砌体 240 组（10m）
        let masonry = doc.rows.iter().find(|r| r.name == "240厚 砌体墙").unwrap();
        assert!((eval_of(&doc, masonry) - 10.0 * 3.0 * 0.24).abs() < 1e-3);
        let pending = doc
            .rows
            .iter()
            .find(|r| r.name == "240厚 墙（材质待核对）")
            .unwrap();
        assert!((eval_of(&doc, pending) - 5.0 * 3.0 * 0.24).abs() < 1e-3);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("带排除原因") && w.contains("不计入砌体/混凝土")),
            "{:?}",
            out.warnings
        );
        // beta.6 待指认明示：1段 3.600m³ 进总计须警告，
        // 汇总口径同数（导出/汇总页共用）
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("含材质待指认墙 1段 3.600m³")),
            "{:?}",
            out.warnings
        );
        let totals = crate::unassigned_material_totals(&doc);
        assert_eq!(totals.row_count, 1, "{totals:?}");
        assert!((totals.volume_m3 - 3.6).abs() < 1e-3, "{totals:?}");
        assert!(
            crate::unassigned_material_warning(&totals)
                .is_some_and(|w| w.contains("3.600m³") && w.contains("结算前须指认"))
        );
        // 逐笔段行备注与段记录带材质依据/标签
        let seg_row = doc
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap_or_else(|| {
                panic!(
                    "逐笔行缺失: {:?}",
                    doc.rows.iter().map(|r| &r.name).collect::<Vec<_>>()
                )
            });
        assert!(
            seg_row.note.contains("材质判定：混凝土剪力墙"),
            "{}",
            seg_row.note
        );
        let seg = seg_row.seg.as_ref().expect("段记录");
        assert_eq!(seg.material_label, "混凝土剪力墙");
        assert!(seg.material_basis.contains("重合98%"));
        assert!(seg.exclusion_reason.is_empty());
    }

    #[test]
    fn small_room_shaft_skipped_force_decoration_restores() {
        let mut input = gold_input();
        input.walls = vec![];
        input.door_windows = vec![];
        input.rooms = vec![
            AutoRoomInput::new("客厅", 25.0, 20.0),
            AutoRoomInput::new("管道井", 1.2, 4.4),
            AutoRoomInput::new("卫生间", 1.8, 5.4).with_force_decoration(),
            // 恰 2.0m² 不小于阈值，正常生成
            AutoRoomInput::new("阳台", 2.0, 6.0),
        ];
        let out = build_auto_takeoff(&input, &[]).unwrap();
        // 井道不生成装修行、不建量测，名单与 warnings 明示
        assert!(!out.rows.iter().any(|r| r.name.starts_with("管道井")));
        assert_eq!(out.skipped_shaft_rooms, ["管道井"]);
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("「管道井」") && w.contains("井道") && w.contains("勾回")),
            "{:?}",
            out.warnings
        );
        assert!(!out.measurements.iter().any(|m| m.label.contains("管道井")));
        // 勾回的小卫生间与恰阈值阳台正常生成，勾回行备注明示
        assert!(out.rows.iter().any(|r| r.name == "卫生间地面"));
        assert!(out.rows.iter().any(|r| r.name == "阳台地面"));
        assert!(out.rows.iter().any(|r| r.name == "房间装修"));
        let wc = out.rows.iter().find(|r| r.name == "卫生间地面").unwrap();
        assert!(wc.note.contains("人工勾回"), "{}", wc.note);

        // 阈值置 0 关闭判定：井道也生成
        input.params.shaft_area_threshold_m2 = 0.0;
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(out.rows.iter().any(|r| r.name == "管道井地面"));
        assert!(out.skipped_shaft_rooms.is_empty());

        // 只有井道房间、无其他输入：报错明示井道跳过而非「输入为空」
        let mut only_shaft = gold_input();
        only_shaft.walls = vec![];
        only_shaft.door_windows = vec![];
        only_shaft.rooms = vec![AutoRoomInput::new("电梯井", 1.5, 5.0)];
        let err = build_auto_takeoff(&only_shaft, &[]).unwrap_err();
        assert!(err.contains("井道") && err.contains("电梯井"), "{err}");
    }

    /// 行所属 L1 分部名（扫描最近的 level 1 分组行）
    fn section_of<'a>(rows: &'a [CalcRow], target: &CalcRow) -> &'a str {
        let mut section = "";
        for row in rows {
            if row.level == 1 && row.kind == RowKind::Group {
                section = &row.name;
            }
            if row == target {
                return section;
            }
        }
        panic!("行不在 rows 中：{}", target.name);
    }

    #[test]
    fn plaster_own_section_masonry_subtotal_m3_only() {
        // beta.31 C3 + 砌体单位核查：金样下砌体行恒 m³、抹灰 m²
        // 单独成分部，砌体工程小计只含 m³（不再同列 m² 致「砌体平方」误读）
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &gold_input()).unwrap();

        // 全部砌体命名结算行单位 m³；全部抹灰结算行单位 m²
        for row in doc.rows.iter().filter(|r| r.kind == RowKind::Item) {
            if row.name.contains("砌体") {
                assert_eq!(row.unit, "m³", "砌体行不得 m²：{}", row.name);
            }
            if row.name.contains("抹灰") {
                assert_eq!(row.unit, "m²", "抹灰行应 m²：{}", row.name);
                assert_eq!(
                    section_of(&doc.rows, row),
                    "墙体抹灰工程",
                    "抹灰须在独立分部：{}",
                    row.name
                );
            }
        }
        let wall = doc.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert_eq!(section_of(&doc.rows, wall), "砌体工程");
        assert!((eval_of(&doc, wall) - 23.31).abs() <= 0.01, "金样 23.31m³");

        // 分组小计：砌体工程只有 m³ 一项，墙体抹灰工程只有 m²
        let evals = evaluate_tree(&doc);
        let group_totals = |name: &str| {
            let idx = doc.rows.iter().position(|r| r.name == name).unwrap();
            evals[idx].group_totals.clone()
        };
        let masonry = group_totals("砌体工程");
        assert_eq!(masonry.len(), 1, "砌体小计不得混入 m²：{masonry:?}");
        assert!((masonry["m³"] - 23.314).abs() < 0.01, "{masonry:?}");
        let plaster = group_totals("墙体抹灰工程");
        assert_eq!(plaster.len(), 1, "{plaster:?}");
        assert!((plaster["m²"] - 194.28).abs() < 0.01, "{plaster:?}");
    }

    fn two_room_input() -> AutoTakeoffInput {
        let mut input = gold_input();
        input.rooms = vec![
            AutoRoomInput {
                door_width_total_m: 0.9,
                opening_area_m2: 1.89,
                ..AutoRoomInput::new("客厅", 24.0, 20.0)
            },
            AutoRoomInput {
                door_width_total_m: 0.9,
                opening_area_m2: 1.5,
                ..AutoRoomInput::new("卧室", 15.0, 16.0)
            },
        ];
        input
    }

    #[test]
    fn room_decoration_summarized_by_type_detail_children_no_double_count() {
        // beta.31 C1：地面/踢脚/墙面三类汇总行 + 逐间子行
        // 客厅 地面24/踢脚1.91/墙面58.11；卧室 地面15/踢脚1.51/墙面46.5
        // 汇总 地面39/踢脚线3.42/墙面104.61
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &two_room_input()).unwrap();
        let evals = evaluate_tree(&doc);
        let find = |name: &str| doc.rows.iter().find(|r| r.name == name).unwrap();
        let eval_named = |name: &str| eval_of(&doc, find(name));

        // 结构：L1 房间装修 > L2 类型组（默认折叠）> L3 子行+汇总行
        assert_eq!(section_of(&doc.rows, find("地面汇总")), "房间装修");
        for group_name in ["地面工程", "踢脚线工程", "墙面工程"] {
            let g = find(group_name);
            assert_eq!((g.kind, g.level, g.collapsed), (RowKind::Group, 2, true));
            let idx = doc.rows.iter().position(|r| r.name == group_name).unwrap();
            assert!(evals[idx].visible, "{group_name} 组头可见");
        }
        for detail_name in ["客厅地面", "卧室地面", "客厅踢脚线", "卧室墙面"] {
            let d = find(detail_name);
            assert_eq!(d.level, 3, "{detail_name}");
            assert!(
                crate::is_summary_detail_row(d),
                "{detail_name} 应带子行标记"
            );
            assert!(!d.var_name.is_empty(), "{detail_name} 应有引用代码");
            let idx = doc.rows.iter().position(|r| r.name == detail_name).unwrap();
            assert!(!evals[idx].visible, "{detail_name} 默认折叠隐藏、展开可见");
        }
        // 逐间子行数值不变
        assert!((eval_named("客厅地面") - 24.0).abs() < 1e-9);
        assert!((eval_named("卧室踢脚线") - 1.51).abs() < 1e-9);
        assert!((eval_named("卧室墙面") - 46.5).abs() < 1e-9);

        // 汇总行公式引用子行变量、数值 = 逐间之和、单位 m²
        for (summary, expect, vars) in [
            ("地面汇总", 39.0, ["D01房1地面", "D01房2地面"]),
            ("踢脚线汇总", 3.42, ["D01房1踢脚", "D01房2踢脚"]),
            ("墙面汇总", 104.61, ["D01房1墙面", "D01房2墙面"]),
        ] {
            let row = find(summary);
            assert_eq!((row.level, row.unit.as_str()), (3, "m²"), "{summary}");
            assert!(!crate::is_summary_detail_row(row), "{summary} 是结算行");
            for v in vars {
                assert!(
                    row.formula.contains(v),
                    "{summary} 公式应引用 {v}：{}",
                    row.formula
                );
            }
            assert!(
                (eval_named(summary) - expect).abs() < 1e-9,
                "{summary} {} != {expect}",
                eval_named(summary)
            );
        }

        // 不双计：类型组小计 = 汇总值（非子行+汇总两倍），
        // 房间装修分部小计 = 三类汇总之和
        let group_sum = |name: &str| {
            let idx = doc.rows.iter().position(|r| r.name == name).unwrap();
            evals[idx].group_totals["m²"]
        };
        assert!((group_sum("地面工程") - 39.0).abs() < 1e-9);
        assert!((group_sum("踢脚线工程") - 3.42).abs() < 1e-9);
        assert!((group_sum("墙面工程") - 104.61).abs() < 1e-9);
        assert!((group_sum("房间装修") - 147.03).abs() < 1e-9);

        // 清单/专业汇总只计三类汇总行，逐间子行不入（附表另列）
        let bill = crate::summarize_by_list_item(&doc);
        for (name, expect) in [
            ("地面汇总", 39.0),
            ("踢脚线汇总", 3.42),
            ("墙面汇总", 104.61),
        ] {
            let e = bill.iter().find(|e| e.item_name == name).unwrap();
            assert!((e.quantity - expect).abs() < 1e-9, "{name} 清单量");
            assert_eq!(e.unit, "m²");
        }
        assert!(
            !bill
                .iter()
                .any(|e| e.item_name.starts_with("客厅") || e.item_name.starts_with("卧室")),
            "逐间子行不得入清单：{bill:?}"
        );
        let by_spec = crate::summarize_by_specialty(&doc);
        let deco = by_spec
            .iter()
            .find(|e| e.specialty == Some(Specialty::Decoration))
            .unwrap();
        assert!((deco.quantity - 147.03).abs() < 1e-9, "装修汇总不双计");

        // 公式检查无错误（子行变量唯一、汇总引用子行无前向/单位冲突）
        let errors: Vec<_> = crate::check_project(&doc)
            .into_iter()
            .filter(|i| i.severity == crate::IssueSeverity::Error)
            .collect();
        assert!(errors.is_empty(), "{errors:?}");

        // 展开类型组后子行与汇总行可见
        for row in doc.rows.iter_mut().filter(|r| r.level == 2) {
            row.collapsed = false;
        }
        let evals = evaluate_tree(&doc);
        let idx = doc.rows.iter().position(|r| r.name == "客厅地面").unwrap();
        assert!(evals[idx].visible, "展开后逐间子行可见");
    }

    #[test]
    fn room_summary_floor_count_multiplies_summary_only() {
        // 同型 3 层：子行单层量、汇总行件数×3，不得双乘
        let mut input = two_room_input();
        input.walls = vec![];
        input.door_windows = vec![];
        input.params.scope_tag = "标准层".into();
        input.params.floor_count = 3;
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &input).unwrap();
        let find = |name: &str| doc.rows.iter().find(|r| r.name == name).unwrap();
        assert_eq!(find("客厅地面").count_expr, "1", "子行保持单层量");
        assert!((eval_of(&doc, find("客厅地面")) - 24.0).abs() < 1e-9);
        assert_eq!(find("地面汇总").count_expr, "3", "汇总行乘件数");
        assert!(
            (eval_of(&doc, find("地面汇总")) - 39.0 * 3.0).abs() < 1e-9,
            "地面汇总应 117 而非双乘 351"
        );
        assert!((eval_of(&doc, find("墙面汇总")) - 104.61 * 3.0).abs() < 1e-9);
        // 分幅变量前缀防多幅重名
        assert_eq!(find("客厅地面").var_name, "D01标准层房1地面");
    }

    #[test]
    fn beta33_plaster_dedup_net_height_and_dw_height_pending() {
        // A3 砌筑净高 5.5-0.6=4.9；A1 有房间抹灰只计一面；A4 未确认高度标待补
        let mut input = two_room_input();
        input.params.storey_height_m = 5.5;
        input.params.beam_height_m = Some(0.6);
        for dw in input.door_windows.iter_mut() {
            dw.height_confirmed = false;
        }
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        let wall = doc.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!(wall.formula.contains("梁高"), "{}", wall.formula);
        assert!(wall.note.contains("砌筑净高"), "{}", wall.note);
        let plaster = doc
            .rows
            .iter()
            .find(|r| r.name.contains("墙面抹灰"))
            .unwrap();
        assert!(plaster.name.contains("单面"), "{}", plaster.name);
        // v1.2.0 P0-2 抹灰同净高 4.9 而非毛层高 5.5
        assert!(plaster.formula.contains("[按净高]"), "{}", plaster.formula);
        assert!(plaster.note.contains("抹灰高度按净高"), "{}", plaster.note);
        assert!(plaster.item_feature.contains("按净高"));
        assert!(
            doc.rows
                .iter()
                .any(|r| r.item_feature.contains("待补门窗高度"))
        );
        assert!(out.wall_volume_m3 > 0.0);
    }

    #[test]
    fn v120_plaster_beam_side_switch_and_confirmed_storey_no_pending() {
        let mut input = two_room_input();
        input.params.storey_height_m = 5.5;
        input.params.storey_height_confirmed = true;
        input.params.beam_height_m = Some(0.6);
        input.params.plaster_include_beam_side = true;
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &input).unwrap();
        let plaster = doc
            .rows
            .iter()
            .find(|r| r.name.contains("墙面抹灰"))
            .unwrap();
        assert!(
            plaster.formula.contains("[含梁侧/按毛层高]"),
            "{}",
            plaster.formula
        );
        assert!(plaster.note.contains("含梁侧/按毛层高"));
        // P0-3 层高已确认：柱/墙行不残留待补参数（层高）
        assert!(
            doc.rows.iter().all(|r| !r.note.contains("待补参数：层高")),
            "{:?}",
            doc.rows.iter().map(|r| &r.note).collect::<Vec<_>>()
        );
    }

    #[test]
    fn beta35_tie_columns_counted_and_deducted_from_masonry() {
        // GZ1 10根 240x240 马牙槎总宽120 柱高=净高3.0；
        // 混凝土=(0.24+0.12)*0.24*3*10=2.592，砌体同额扣除
        let mut input = gold_input();
        let base = build_auto_takeoff(&input, &[]).unwrap();
        let mut tie = AutoTieColumnInput::new("GZ1", 10, 0.24, 0.24);
        tie.tooth_width_m = 0.12;
        tie.wall_thickness_m = Some(0.24);
        input.tie_columns = vec![tie];
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert_eq!(out.tie_column_count, 10);
        assert!(
            (out.tie_column_volume_m3 - 2.592).abs() < 1e-9,
            "{}",
            out.tie_column_volume_m3
        );
        assert!((out.tie_column_masonry_deduction_m3 - 2.592).abs() < 1e-9);
        assert!(
            (base.wall_volume_m3 - out.wall_volume_m3 - 2.592).abs() < 1e-6,
            "砌体应扣构造柱: {} -> {}",
            base.wall_volume_m3,
            out.wall_volume_m3
        );
        let row = doc
            .rows
            .iter()
            .find(|r| r.name.contains("构造柱 GZ1"))
            .unwrap();
        assert_eq!(row.unit, "m³");
        assert!(row.formula.contains("马牙槎"), "{}", row.formula);
        assert!((eval_of(&doc, row) - 2.592).abs() < 1e-6);
        let wall = doc.rows.iter().find(|r| r.name.contains("砌体墙")).unwrap();
        assert!(wall.formula.contains("扣构造柱体积"), "{}", wall.formula);
        // 指明墙厚无该组：不串扣、警告
        let mut input2 = gold_input();
        let mut tie2 = AutoTieColumnInput::new("GZ2", 2, 0.2, 0.2);
        tie2.wall_thickness_m = Some(0.2);
        tie2.section_confirmed = false;
        input2.tie_columns = vec![tie2];
        let out2 = build_auto_takeoff(&input2, &[]).unwrap();
        assert_eq!(out2.tie_column_masonry_deduction_m3, 0.0);
        assert!(
            out2.warnings.iter().any(|w| w.contains("不串扣")),
            "{:?}",
            out2.warnings
        );
        assert!(
            out2.warnings.iter().any(|w| w.contains("占位推定")),
            "{:?}",
            out2.warnings
        );
    }

    #[test]
    fn v130_segment_rows_reconcile_with_group_golden() {
        // 金样五段带段 ID、洞口扣减逐段给出：逐笔和 = 分组金标
        // 23.3136，组小计行保留，抹灰仍组行 m²
        let mut input = gold_input();
        let ids = ["W001", "W002", "W003", "W004", "W005"];
        for (w, id) in input.walls.iter_mut().zip(ids) {
            w.segment_id = id.to_string();
            w.confirmed = true;
        }
        input.walls[0].segment_a = Some((0.0, 0.0));
        input.walls[0].segment_b = Some((8000.0, 0.0));
        // 窗洞扣 W001、门洞扣 W005（逐段已算体积）
        input.walls[0].opening_deduction_m3 = 1.5 * 1.5 * 0.24;
        input.walls[4].opening_deduction_m3 = 0.9 * 2.1 * 0.24;
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        let out = apply_auto_takeoff(&mut doc, &input).unwrap();
        assert!(
            (out.wall_volume_m3 - 23.3136).abs() < 1e-6,
            "逐笔和 {} 应与金标 23.3136 对账",
            out.wall_volume_m3
        );
        // 组小计行（L2 Group）+ 五段逐笔行（L3 Item）
        let header = doc
            .rows
            .iter()
            .find(|r| r.name.contains("组小计"))
            .expect("应有组小计行");
        assert_eq!(header.kind, RowKind::Group);
        assert_eq!(header.level, 2);
        assert!(header.note.contains("对账一致"), "{}", header.note);
        let seg_rows: Vec<&CalcRow> = doc
            .rows
            .iter()
            .filter(|r| r.kind == RowKind::Item && r.level == 3 && r.unit == "m³")
            .collect();
        assert_eq!(seg_rows.len(), 5, "{:?}", doc.rows);
        for (row, id) in seg_rows.iter().zip(ids) {
            assert!(row.name.contains(id), "{}", row.name);
            assert!(row.name.contains("240厚"), "{}", row.name);
            assert!(row.name.contains("长"), "{}", row.name);
            assert!(
                row.note.contains(&format!("来源绑定段ID {id}")),
                "{}",
                row.note
            );
            assert!(
                row.source_label.as_deref().unwrap_or_default().contains(id),
                "{:?}",
                row.source_label
            );
        }
        // 逐段公式求值和 = 金标（行小计 3 位小数舍入内）
        let eval_sum: f64 = seg_rows.iter().map(|r| eval_of(&doc, r)).sum();
        assert!((eval_sum - 23.3136).abs() < 0.01, "{eval_sum}");
        // W001 公式明示本段洞口扣减，量测标签绑定段 ID
        assert!(
            seg_rows[0].formula.contains("扣本段门窗洞口体积"),
            "{}",
            seg_rows[0].formula
        );
        assert!(
            doc.measurements
                .iter()
                .any(|m| m.label.contains("墙段W001中心线长")),
            "{:?}",
            doc.measurements
        );
        // 抹灰仍为组行 m² 单独分部
        assert!(
            doc.rows
                .iter()
                .any(|r| r.unit == "m²" && r.name.contains("墙面抹灰")),
            "{:?}",
            doc.rows
        );
        // 无段 ID 分组模式无组小计、单行金标不变
        let grouped = build_auto_takeoff(&gold_input(), &[]).unwrap();
        assert!((grouped.wall_volume_m3 - 23.3136).abs() < 1e-6);
        assert!(!grouped.rows.iter().any(|r| r.name.contains("组小计")));
    }

    #[test]
    fn segment_record_rule_version_and_param_snapshot() {
        // 逐笔行段记录带规则版本 v1 与实际参数快照（层高/梁高），
        // 时间戳生成时留空（app 编辑/确认时打戳）
        let mk = |beam: Option<f64>| AutoTakeoffInput {
            params: AutoTakeoffParams {
                storey_height_m: 5.5,
                storey_height_confirmed: true,
                beam_height_m: beam,
                include_wall_plaster: false,
                ..AutoTakeoffParams::default()
            },
            walls: vec![
                AutoWallInput::new(4.0, 0.24)
                    .with_segment("W001", Some((0.0, 0.0)), Some((4000.0, 0.0)))
                    .with_opening_deduction_complete(true),
            ],
            ..AutoTakeoffInput::default()
        };
        let out = build_auto_takeoff(&mk(Some(0.6)), &[]).unwrap();
        let seg = out
            .rows
            .iter()
            .find_map(|r| r.seg.clone())
            .expect("逐笔行应带段记录");
        assert_eq!(seg.rule_version, "v1");
        assert_eq!(seg.param_snapshot, "层高=5.5m 梁高=0.6m");
        assert_eq!(seg.updated_at, "");
        assert_eq!(seg.verified_at, "");
        // 未扣梁高时快照只写实际层高，不臆造梁高
        let out = build_auto_takeoff(&mk(None), &[]).unwrap();
        let seg = out.rows.iter().find_map(|r| r.seg.clone()).unwrap();
        assert_eq!(seg.rule_version, "v1");
        assert_eq!(seg.param_snapshot, "层高=5.5m");
    }

    #[test]
    fn v130_segment_height_manual_deduction_confirmed_flags() {
        // W001 逐段高 2.5 + 人工扣减 0.1（带说明）；W002 未确认
        // 带异常标记 + 本段柱重叠 0.05。自动/人工分开记账
        let mut w1 = AutoWallInput::new(4.0, 0.24)
            .with_segment("W001", Some((0.0, 0.0)), Some((4000.0, 0.0)))
            .with_segment_flags(vec!["桥接".into()])
            .with_height_m(2.5)
            .with_confirmed(true)
            .with_manual_deduction(0.1, "过梁另计");
        w1.layer = "墙体".into();
        let w2 = AutoWallInput::new(4.0, 0.24)
            .with_segment("W002", None, None)
            .with_segment_flags(vec!["碎段".into(), "自由端".into()])
            .with_column_overlap_deduction_m3(0.05);
        let input = AutoTakeoffInput {
            params: AutoTakeoffParams {
                drawing_id: "D01".into(),
                storey_height_m: 3.0,
                storey_height_confirmed: true,
                ..AutoTakeoffParams::default()
            },
            walls: vec![w1, w2],
            ..AutoTakeoffInput::default()
        };
        let out = build_auto_takeoff(&input, &[]).unwrap();
        // W001 4×2.5×0.24-0.1=2.3；W002 4×3×0.24-0.05=2.83
        assert!(
            (out.wall_volume_m3 - 5.13).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        let r1 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap();
        assert!(r1.formula.contains("逐段墙高"), "{}", r1.formula);
        assert!(r1.formula.contains("[人工扣减]"), "{}", r1.formula);
        assert!(r1.note.contains("人工扣减 0.1000m³"), "{}", r1.note);
        assert!(r1.note.contains("说明：过梁另计"), "{}", r1.note);
        assert!(r1.note.contains("自动扣减合计 0.0000m³"), "{}", r1.note);
        assert!(r1.note.contains("本段已人工确认"), "{}", r1.note);
        assert!(r1.note.contains("段标记[桥接]"), "{}", r1.note);
        let r2 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W002"))
            .unwrap();
        assert!(r2.formula.contains("扣本段柱重叠体积"), "{}", r2.formula);
        assert!(!r2.formula.contains("人工扣减"), "{}", r2.formula);
        assert!(r2.note.contains("待核对：本段未确认"), "{}", r2.note);
        assert!(
            out.warnings.iter().any(|w| w.contains("未人工确认")),
            "{:?}",
            out.warnings
        );
        assert!(
            out.warnings.iter().any(|w| w.contains("异常标记")),
            "{:?}",
            out.warnings
        );
        // 组小计备注明示与分组口径差（逐段高/人工扣减所致）
        let header = out.rows.iter().find(|r| r.name.contains("组小计")).unwrap();
        assert!(header.note.contains("差 -0.5800m³"), "{}", header.note);
        // 人工扣减无说明警告
        let input2 = AutoTakeoffInput {
            walls: vec![
                AutoWallInput::new(4.0, 0.24)
                    .with_segment("W001", None, None)
                    .with_manual_deduction(0.1, ""),
            ],
            ..input.clone()
        };
        let out2 = build_auto_takeoff(&input2, &[]).unwrap();
        assert!(
            out2.warnings
                .iter()
                .any(|w| w.contains("人工扣减") && w.contains("无说明")),
            "{:?}",
            out2.warnings
        );
    }

    #[test]
    fn v130_column_overlap_apportioned_by_length_not_first_segment() {
        // 分摊辅助：按段长比例、合计严格相等、禁止全压第一段
        let shares = apportion_deduction_by_length(0.9, &[1.0, 2.0, 3.0]);
        assert_eq!(shares.len(), 3);
        assert!((shares[0] - 0.15).abs() < 1e-12, "{shares:?}");
        assert!((shares[1] - 0.3).abs() < 1e-12, "{shares:?}");
        assert!((shares[2] - 0.45).abs() < 1e-12, "{shares:?}");
        assert!((shares.iter().sum::<f64>() - 0.9).abs() < 1e-12);
        assert!(apportion_deduction_by_length(1.0, &[]).is_empty());
        assert_eq!(
            apportion_deduction_by_length(0.0, &[1.0, 2.0]),
            vec![0.0, 0.0]
        );
        // 组级总量写入各段：2m/6m 两段分 0.8 → 0.2/0.6
        let mut walls = vec![
            AutoWallInput::new(2.0, 0.24).with_segment("W001", None, None),
            AutoWallInput::new(6.0, 0.24).with_segment("W002", None, None),
        ];
        distribute_column_overlap_deduction_by_length(&mut walls, 0.8);
        assert!((walls[0].column_overlap_deduction_m3 - 0.2).abs() < 1e-12);
        assert!((walls[1].column_overlap_deduction_m3 - 0.6).abs() < 1e-12);
        for w in &mut walls {
            w.confirmed = true;
        }
        let input = AutoTakeoffInput {
            params: AutoTakeoffParams {
                storey_height_confirmed: true,
                ..AutoTakeoffParams::default()
            },
            walls,
            ..AutoTakeoffInput::default()
        };
        let out = build_auto_takeoff(&input, &[]).unwrap();
        // 8×3×0.24-0.8=4.96，逐段公式各扣本段分摊量
        assert!(
            (out.wall_volume_m3 - 4.96).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        let r1 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap();
        let r2 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W002"))
            .unwrap();
        // E3：组级柱重叠分摊公式/备注统一标「分摊」，不冒充本段
        assert!(
            r1.formula.contains("-0.2[扣柱重叠体积·按段长分摊]"),
            "{}",
            r1.formula
        );
        assert!(
            r2.formula.contains("-0.6[扣柱重叠体积·按段长分摊]"),
            "{}",
            r2.formula
        );
        assert!(r1.note.contains("柱重叠 0.2000m³（分摊）"), "{}", r1.note);
        assert!(
            r1.item_feature.contains("含分摊扣减"),
            "{}",
            r1.item_feature
        );
        let detail = out
            .segment_deductions
            .iter()
            .find(|d| d.segment_id == "W001")
            .unwrap();
        assert_eq!(detail.auto_deductions.len(), 1);
        assert!(detail.auto_deductions[0].apportioned);
        assert_eq!(detail.display_lines(), vec!["柱重叠 0.2000m³（分摊）"]);
    }

    #[test]
    fn v130_opening_area_apportioned_and_mixed_rest_and_duplicate_id() {
        // 洞口只给组级面积（挂载 240）：逐笔按段长分摊体积并警告，
        // 总量与分组口径一致 8×3×0.24-1.5×1.5×0.24=5.22
        let walls = vec![
            AutoWallInput::new(2.0, 0.24)
                .with_segment("W001", None, None)
                .with_confirmed(true),
            AutoWallInput::new(6.0, 0.24)
                .with_segment("W002", None, None)
                .with_confirmed(true),
        ];
        let input = AutoTakeoffInput {
            params: AutoTakeoffParams {
                storey_height_confirmed: true,
                ..AutoTakeoffParams::default()
            },
            walls,
            door_windows: vec![
                AutoDoorWindowInput::new(DoorWindowKind::Window, 1.5, 1.5, 1)
                    .with_mounted_wall_thickness(0.24),
            ],
            ..AutoTakeoffInput::default()
        };
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!(
            (out.wall_volume_m3 - 5.22).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        assert!(
            out.warnings.iter().any(|w| w.contains("按段长比例分摊")),
            "{:?}",
            out.warnings
        );
        let r1 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap();
        assert!(
            r1.formula.contains("扣门窗洞口体积·按段长分摊"),
            "{}",
            r1.formula
        );
        assert!(r1.formula.contains("-0.135["), "{}", r1.formula);

        // 混合：一段带 ID + 一段无 ID（fallback）→ 逐笔行 + 无段ID汇总行
        let input = AutoTakeoffInput {
            walls: vec![
                AutoWallInput::new(4.0, 0.24)
                    .with_segment("W001", None, None)
                    .with_confirmed(true),
                AutoWallInput::new(2.0, 0.24),
            ],
            ..input.clone()
        };
        let mut input = input;
        input.door_windows = Vec::new();
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!((out.wall_volume_m3 - 6.0 * 3.0 * 0.24).abs() < 1e-9);
        assert!(out.rows.iter().any(|r| r.name.starts_with("W001")));
        assert!(
            out.rows.iter().any(|r| r.name.contains("无段ID汇总")),
            "{:?}",
            out.rows.iter().map(|r| &r.name).collect::<Vec<_>>()
        );

        // 段 ID 重复：警告 + 量测标签 #n 区分，总量不串
        let input = AutoTakeoffInput {
            walls: vec![
                AutoWallInput::new(2.0, 0.24)
                    .with_segment("W001", None, None)
                    .with_confirmed(true),
                AutoWallInput::new(6.0, 0.24)
                    .with_segment("W001", None, None)
                    .with_confirmed(true),
            ],
            ..input.clone()
        };
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert!((out.wall_volume_m3 - 8.0 * 3.0 * 0.24).abs() < 1e-9);
        assert!(
            out.warnings.iter().any(|w| w.contains("段 ID W001 重复")),
            "{:?}",
            out.warnings
        );
        assert!(
            out.measurements
                .iter()
                .any(|m| m.label.contains("墙段W001#1中心线长"))
                && out
                    .measurements
                    .iter()
                    .any(|m| m.label.contains("墙段W001#2中心线长")),
            "{:?}",
            out.measurements
        );
    }

    #[test]
    fn v130_wall_input_old_json_serde_default_compat() {
        // 旧数据无 v1.3.0 字段：段 ID 空（分组模式）、未确认、
        // 无逐段高/人工扣减/标记/端点
        let old: AutoWallInput =
            serde_json::from_str(r#"{"centerline_length_m":8.0,"thickness_m":0.24}"#).unwrap();
        assert_eq!(old.segment_id, "");
        assert_eq!(old.segment_a, None);
        assert_eq!(old.segment_b, None);
        assert!(old.segment_flags.is_empty());
        assert_eq!(old.height_m, None);
        assert!(!old.confirmed);
        assert_eq!(old.manual_deduction_m3, 0.0);
        assert_eq!(old.manual_deduction_note, "");
        // E2/E4/E5 新字段旧数据默认：类型其他、来源键空、
        // 完整性未声明、非分摊、无拆分来源
        assert_eq!(old.manual_deduction_kind, ManualDeductionKind::Other);
        assert_eq!(old.manual_deduction_source_key, "");
        assert!(!old.column_overlap_apportioned);
        assert_eq!(old.opening_deduction_complete, None);
        assert!(old.opening_source_keys.is_empty());
        assert_eq!(old.split_parent, "");
    }

    #[test]
    fn e2_manual_kind_source_overlap_and_auto_details() {
        // W001 已自动扣：本段洞口 0.4536（C1515）+ 柱重叠分摊
        // 0.06 + 构造柱分摊 0.0864（GZ1）；人工再扣构造柱
        // GZ1 0.05 → 确定双扣警告+待核对（量不静默删除）
        let mut w1 = AutoWallInput::new(4.0, 0.24)
            .with_segment("W001", Some((0.0, 0.0)), Some((4000.0, 0.0)))
            .with_confirmed(true)
            .with_opening_deduction_m3(0.4536)
            .with_opening_deduction_complete(true)
            .with_manual_deduction_typed(0.05, ManualDeductionKind::TieColumn, "gz1", "构造柱另扣");
        w1.opening_source_keys = vec!["C1515".into()];
        let w2 = AutoWallInput::new(4.0, 0.24)
            .with_segment("W002", Some((4000.0, 0.0)), Some((8000.0, 0.0)))
            .with_confirmed(true)
            .with_opening_deduction_complete(true)
            .with_manual_deduction_typed(0.03, ManualDeductionKind::Other, "QZ-1", "签证");
        let mut walls = vec![w1, w2];
        distribute_column_overlap_deduction_by_length(&mut walls, 0.12);
        let mut tie = AutoTieColumnInput::new("GZ1", 1, 0.24, 0.24);
        tie.height_m = Some(3.0);
        tie.wall_thickness_m = Some(0.24);
        let input = AutoTakeoffInput {
            params: AutoTakeoffParams {
                storey_height_confirmed: true,
                ..AutoTakeoffParams::default()
            },
            walls,
            tie_columns: vec![tie],
            ..AutoTakeoffInput::default()
        };
        let out = build_auto_takeoff(&input, &[]).unwrap();
        let detail = out
            .segment_deductions
            .iter()
            .find(|d| d.segment_id == "W001")
            .unwrap();
        // 自动明细三条齐全：洞口本段、柱重叠分摊、构造柱分摊
        assert_eq!(detail.auto_deductions.len(), 3, "{detail:?}");
        let by_kind = |k: AutoDeductionKind| {
            detail
                .auto_deductions
                .iter()
                .find(|d| d.kind == k)
                .unwrap()
                .clone()
        };
        assert!(!by_kind(AutoDeductionKind::Opening).apportioned);
        assert_eq!(
            by_kind(AutoDeductionKind::Opening).source_keys,
            vec!["C1515".to_string()]
        );
        assert!(by_kind(AutoDeductionKind::ColumnOverlap).apportioned);
        let tie_detail = by_kind(AutoDeductionKind::TieColumn);
        assert!(tie_detail.apportioned);
        assert_eq!(tie_detail.source_keys, vec!["GZ1".to_string()]);
        assert!((tie_detail.amount_m3 - 0.0864).abs() < 1e-9);
        assert_eq!(
            detail.manual_overlap.level,
            crate::ManualDeductionOverlap::Definite
        );
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("确定双扣") && w.contains("W001")),
            "{:?}",
            out.warnings
        );
        let r1 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap();
        assert!(r1.note.contains("类型构造柱"), "{}", r1.note);
        assert!(r1.note.contains("来源键gz1"), "{}", r1.note);
        assert!(r1.note.contains("构造柱 0.0864m³（分摊）"), "{}", r1.note);
        assert!(r1.note.contains("门窗洞口 0.4536m³（本段）"), "{}", r1.note);
        assert!(
            r1.formula.contains("[扣构造柱体积·按段长分摊]"),
            "{}",
            r1.formula
        );
        assert!(
            r1.formula.contains("[扣柱重叠体积·按段长分摊]"),
            "{}",
            r1.formula
        );
        assert!(
            r1.item_feature.contains("双扣待核对"),
            "{}",
            r1.item_feature
        );
        // 已确认但双扣待核对 → 红灯待核对，不绿灯
        assert_eq!(r1.review_status, ReviewStatus::Pending);
        // 段记录落盘：类型/来源键/自动明细/完整性齐全
        let seg = r1.seg.as_ref().expect("core 应直接填段记录");
        assert_eq!(seg.manual_deduction_kind, ManualDeductionKind::TieColumn);
        assert_eq!(seg.manual_deduction_source_key, "gz1");
        assert_eq!(seg.auto_deductions.len(), 3);
        assert_eq!(
            seg.opening_deduction_completeness,
            OpeningDeductionCompleteness::Complete
        );
        assert_eq!(
            seg.manual_deduction_overlap_check().level,
            crate::ManualDeductionOverlap::Definite
        );
        // 重合判定表：同类无来源键=可能；具体异键=无；其他=无
        let possible = check_manual_deduction_overlap(
            ManualDeductionKind::DoorWindow,
            "",
            0.1,
            &detail.auto_deductions,
        );
        assert_eq!(possible.level, crate::ManualDeductionOverlap::Possible);
        let distinct = check_manual_deduction_overlap(
            ManualDeductionKind::TieColumn,
            "GZ9",
            0.1,
            &detail.auto_deductions,
        );
        assert_eq!(distinct.level, crate::ManualDeductionOverlap::None);
        let other = check_manual_deduction_overlap(
            ManualDeductionKind::Other,
            "",
            0.1,
            &detail.auto_deductions,
        );
        assert_eq!(other.level, crate::ManualDeductionOverlap::None);
        // 来源键命中自动明细通用键同样确定双扣
        let by_generic = check_manual_deduction_overlap(
            ManualDeductionKind::Other,
            "column-overlap:group:240",
            0.1,
            &detail.auto_deductions,
        );
        assert_eq!(by_generic.level, crate::ManualDeductionOverlap::Definite);
    }

    #[test]
    fn e4_opening_completeness_and_group_diff_rounding_tol() {
        let base_walls = |opening_w1: f64| {
            vec![
                AutoWallInput::new(4.0, 0.24)
                    .with_segment("W001", None, None)
                    .with_confirmed(true)
                    .with_opening_deduction_m3(opening_w1),
                AutoWallInput::new(4.0, 0.24)
                    .with_segment("W002", None, None)
                    .with_confirmed(true),
            ]
        };
        let mk = |walls: Vec<AutoWallInput>| AutoTakeoffInput {
            params: AutoTakeoffParams {
                storey_height_confirmed: true,
                ..AutoTakeoffParams::default()
            },
            walls,
            door_windows: vec![
                AutoDoorWindowInput::new(DoorWindowKind::Window, 1.5, 1.5, 1)
                    .with_mounted_wall_thickness(0.24),
            ],
            ..AutoTakeoffInput::default()
        };
        // 组级洞口 2.25m²×0.24=0.54；逐段和 0.53 差 -0.01
        // （旧阈值 0.05/10% 不警告）→ 现在超舍入级警告+未完整
        let out = build_auto_takeoff(&mk(base_walls(0.53)), &[]).unwrap();
        assert!(
            out.warnings.iter().any(|w| w.contains("超舍入级")),
            "{:?}",
            out.warnings
        );
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("洞口扣减完整性待核对")),
            "{:?}",
            out.warnings
        );
        assert!(
            out.segment_deductions
                .iter()
                .all(|d| { d.opening_completeness == OpeningDeductionCompleteness::Incomplete })
        );
        let r1 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap();
        assert!(r1.note.contains("洞口扣减未完整，待核对"), "{}", r1.note);
        assert_eq!(r1.review_status, ReviewStatus::Pending);
        // 差 0.0004 在舍入级内 → 完整、无组级差异警告、绿灯
        let out = build_auto_takeoff(&mk(base_walls(0.5396)), &[]).unwrap();
        assert!(
            !out.warnings.iter().any(|w| w.contains("超舍入级")),
            "{:?}",
            out.warnings
        );
        assert!(
            out.segment_deductions
                .iter()
                .all(|d| { d.opening_completeness == OpeningDeductionCompleteness::Complete })
        );
        let r1 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap();
        assert_eq!(r1.review_status, ReviewStatus::Verified);
        // 逐段和偏大 → 不一致（疑重复扣）
        let out = build_auto_takeoff(&mk(base_walls(0.60)), &[]).unwrap();
        assert!(
            out.segment_deductions
                .iter()
                .all(|d| { d.opening_completeness == OpeningDeductionCompleteness::Mismatch })
        );
        // 只有组级面积 → 分摊标记（公式/备注/明细统一分摊）
        let out = build_auto_takeoff(&mk(base_walls(0.0)), &[]).unwrap();
        assert!(
            out.segment_deductions
                .iter()
                .all(|d| { d.opening_completeness == OpeningDeductionCompleteness::Apportioned })
        );
        let r1 = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap();
        assert!(r1.note.contains("门窗洞口 0.2700m³（分摊）"), "{}", r1.note);
        assert!(r1.note.contains("洞口扣减组级分摊，待核对"), "{}", r1.note);
        // 显式声明未完整（无门窗输入）同样标待核对
        let mut input = mk(vec![
            AutoWallInput::new(4.0, 0.24)
                .with_segment("W001", None, None)
                .with_confirmed(true)
                .with_opening_deduction_complete(false),
        ]);
        input.door_windows = Vec::new();
        let out = build_auto_takeoff(&input, &[]).unwrap();
        assert_eq!(
            out.segment_deductions[0].opening_completeness,
            OpeningDeductionCompleteness::Incomplete
        );
        assert!(
            out.warnings
                .iter()
                .any(|w| w.contains("洞口扣减完整性待核对")),
            "{:?}",
            out.warnings
        );
    }

    #[test]
    fn e5_segment_refill_validation_endpoints_and_length() {
        let old = WallSegmentRecord {
            id: "W001".into(),
            a: Some((0.0, 0.0)),
            b: Some((4000.0, 0.0)),
            length_m: 4.0,
            thickness_m: 0.24,
            height_m: Some(2.5),
            confirmed: true,
            manual_deduction_m3: 0.1,
            manual_deduction_note: "签证".into(),
            manual_deduction_kind: ManualDeductionKind::Other,
            manual_deduction_source_key: "QZ-1".into(),
            ..Default::default()
        };
        let fresh = |a: (f64, f64), b: (f64, f64), len: f64| {
            AutoWallInput::new(len, 0.24).with_segment("W001", Some(a), Some(b))
        };
        // 同段（端点互换）校验过，人工状态全回填
        let mut wall = fresh((4000.0, 0.0), (0.0, 0.0), 4.0);
        let v = refill_segment_state(&mut wall, &old);
        assert!(v.is_ok(), "{v:?}");
        assert!(wall.confirmed);
        assert_eq!(wall.manual_deduction_m3, 0.1);
        assert_eq!(wall.manual_deduction_source_key, "QZ-1");
        assert_eq!(wall.height_m, Some(2.5));
        // 端点移位 0.5m（同 ID 已是另一段）→ 不套用、标待核对
        let mut wall = fresh((500.0, 0.0), (4500.0, 0.0), 4.0);
        let v = refill_segment_state(&mut wall, &old);
        assert!(!v.is_ok(), "{v:?}");
        assert!(v.pending_note().contains("端点已移位"), "{v:?}");
        assert!(!wall.confirmed);
        assert_eq!(wall.manual_deduction_m3, 0.0);
        assert_eq!(wall.height_m, None);
        assert!(wall.segment_flags.iter().any(|f| f == "回填待核对"));
        // 段长变 4.0→4.5 → 不套用
        let mut wall = fresh((0.0, 0.0), (4500.0, 0.0), 4.5);
        let v = refill_segment_state(&mut wall, &old);
        assert!(!v.is_ok() && v.pending_note().contains("段长已变"), "{v:?}");
        assert_eq!(wall.manual_deduction_m3, 0.0);
        // 新段无端点几何 → 无法校验，不静默套用
        let mut wall = AutoWallInput::new(4.0, 0.24).with_segment("W001", None, None);
        let v = refill_segment_state(&mut wall, &old);
        assert!(!v.is_ok(), "{v:?}");
        assert_eq!(wall.manual_deduction_m3, 0.0);
        // 旧记录无人工状态 → 恒过（无可套用，不误报待核对）
        let blank = WallSegmentRecord {
            id: "W001".into(),
            ..Default::default()
        };
        let mut wall = fresh((500.0, 0.0), (4500.0, 0.0), 4.0);
        assert!(refill_segment_state(&mut wall, &blank).is_ok());
        assert!(!wall.segment_flags.iter().any(|f| f == "回填待核对"));
    }

    #[test]
    fn manual_thickness_scales_opening_and_refills() {
        // 图示厚 240、洞口扣减 0.4536（=1.89m²×0.24），
        // 人工改厚 200：体积=4×3×0.20−0.4536×200/240=2.022
        let mk = |walls: Vec<AutoWallInput>| AutoTakeoffInput {
            params: AutoTakeoffParams {
                storey_height_confirmed: true,
                ..AutoTakeoffParams::default()
            },
            walls,
            ..AutoTakeoffInput::default()
        };
        let wall = AutoWallInput::new(4.0, 0.24)
            .with_segment("W001", Some((0.0, 0.0)), Some((4000.0, 0.0)))
            .with_opening_deduction_m3(0.4536)
            .with_opening_deduction_complete(true)
            .with_manual_thickness_m(0.20);
        let out = build_auto_takeoff(&mk(vec![wall]), &[]).unwrap();
        assert!(
            (out.wall_volume_m3 - 2.022).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        let seg_row = out
            .rows
            .iter()
            .find(|r| r.name.starts_with("W001"))
            .unwrap();
        assert!(seg_row.formula.contains("[墙厚200]"), "{}", seg_row.formula);
        assert!(seg_row.formula.contains("-0.378["), "{}", seg_row.formula);
        assert!(seg_row.note.contains("人工改墙厚200mm"), "{}", seg_row.note);
        let seg = seg_row.seg.clone().unwrap();
        assert_eq!(seg.thickness_m, 0.24);
        assert_eq!(seg.manual_thickness_m, Some(0.20));
        assert_eq!(seg.effective_thickness_m(), 0.20);
        // 重新生成回填：新识别段图示厚仍 240，校验过且
        // 人工厚保留（不被误判段已变）
        let mut fresh = AutoWallInput::new(4.0, 0.24)
            .with_segment("W001", Some((0.0, 0.0)), Some((4000.0, 0.0)))
            .with_opening_deduction_m3(0.4536)
            .with_opening_deduction_complete(true);
        assert!(refill_segment_state(&mut fresh, &seg).is_ok());
        assert_eq!(fresh.manual_thickness_m, Some(0.20));
        let out2 = build_auto_takeoff(&mk(vec![fresh]), &[]).unwrap();
        assert!((out2.wall_volume_m3 - 2.022).abs() < 1e-9);
    }

    #[test]
    fn f_regenerate_refill_manual_deduction_and_split_leaves() {
        // 首生成：W001 8m、W002 4m（带本段洞口 0.24）
        let mk_walls = || {
            vec![
                AutoWallInput::new(8.0, 0.24)
                    .with_segment("W001", Some((0.0, 0.0)), Some((8000.0, 0.0)))
                    .with_opening_deduction_complete(true),
                AutoWallInput::new(4.0, 0.24)
                    .with_segment("W002", Some((0.0, 4000.0)), Some((4000.0, 4000.0)))
                    .with_opening_deduction_m3(0.24)
                    .with_opening_deduction_complete(true),
            ]
        };
        let mk_input = |walls: Vec<AutoWallInput>| AutoTakeoffInput {
            params: AutoTakeoffParams {
                storey_height_confirmed: true,
                ..AutoTakeoffParams::default()
            },
            walls,
            ..AutoTakeoffInput::default()
        };
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &mk_input(mk_walls())).unwrap();
        // 用户编辑：W001 人工扣减 0.2（其他/QZ-1）+确认；
        // W002 中点拆分两叶各人工扣减 0.05+确认
        let seg_of = |doc: &ProjectDoc, id: &str| {
            doc.rows
                .iter()
                .find_map(|r| r.seg.clone().filter(|sg| sg.id == id))
                .unwrap()
        };
        let mut old_w001 = seg_of(&doc, "W001");
        old_w001.confirmed = true;
        old_w001.manual_deduction_m3 = 0.2;
        old_w001.manual_deduction_kind = ManualDeductionKind::Other;
        old_w001.manual_deduction_source_key = "QZ-1".into();
        old_w001.manual_deduction_note = "签证".into();
        let parent_w002 = seg_of(&doc, "W002");
        let leaves: Vec<WallSegmentRecord> = ["W002a", "W002b"]
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let mut leaf = parent_w002.clone();
                leaf.id = id.to_string();
                leaf.a = Some((i as f64 * 2000.0, 4000.0));
                leaf.b = Some(((i + 1) as f64 * 2000.0, 4000.0));
                leaf.length_m = 2.0;
                leaf.confirmed = true;
                leaf.manual_deduction_m3 = 0.05;
                leaf.manual_deduction_note = "拆分扣减".into();
                leaf.split_parent = "W002".into();
                leaf
            })
            .collect();
        // 重新生成：新识别墙段经回填/拆分展开助手套用人工状态
        let fresh = mk_walls();
        let mut w001 = fresh[0].clone();
        assert!(refill_segment_state(&mut w001, &old_w001).is_ok());
        let (leaf_walls, v) = expand_split_segment_leaves(&fresh[1], &leaves);
        assert!(v.is_ok(), "{v:?}");
        assert_eq!(leaf_walls.len(), 2);
        let mut walls = vec![w001];
        walls.extend(leaf_walls);
        let out = apply_auto_takeoff(&mut doc, &mk_input(walls)).unwrap();
        // 毛量 (8+2+2)×3×0.24=8.64，扣洞口 0.24、人工 0.2+0.05×2
        assert!(
            (out.wall_volume_m3 - (8.64 - 0.24 - 0.30)).abs() < 1e-9,
            "{}",
            out.wall_volume_m3
        );
        for id in ["W001", "W002a", "W002b"] {
            let row = doc.rows.iter().find(|r| r.name.starts_with(id)).unwrap();
            assert_eq!(
                row.formula.matches("[人工扣减]").count(),
                1,
                "{id} 人工扣减不得重复: {}",
                row.formula
            );
            assert_eq!(row.review_status, ReviewStatus::Verified, "{id}");
        }
        let seg_a = seg_of(&doc, "W002a");
        assert_eq!(seg_a.split_parent, "W002");
        assert_eq!(seg_a.manual_deduction_m3, 0.05);
        // 叶段洞口按比例各半 0.12
        let row_a = doc
            .rows
            .iter()
            .find(|r| r.name.starts_with("W002a"))
            .unwrap();
        assert!(
            row_a.formula.contains("-0.12[扣本段门窗洞口体积]"),
            "{}",
            row_a.formula
        );
        let seg_w001 = seg_of(&doc, "W001");
        assert_eq!(seg_w001.manual_deduction_source_key, "QZ-1");
        // 再生成一次行数不变、人工扣减不叠加（防重复计量）
        let row_count = doc.rows.len();
        let fresh = mk_walls();
        let mut w001 = fresh[0].clone();
        refill_segment_state(&mut w001, &seg_w001);
        let (leaf_walls, _) =
            expand_split_segment_leaves(&fresh[1], &[seg_of(&doc, "W002a"), seg_of(&doc, "W002b")]);
        let mut walls = vec![w001];
        walls.extend(leaf_walls);
        let out2 = apply_auto_takeoff(&mut doc, &mk_input(walls)).unwrap();
        assert_eq!(doc.rows.len(), row_count);
        assert!((out2.wall_volume_m3 - out.wall_volume_m3).abs() < 1e-9);
        // 父段已移位时拆分叶段不展开套用（E5）
        let moved_parent = AutoWallInput::new(4.0, 0.24).with_segment(
            "W002",
            Some((0.0, 5000.0)),
            Some((4000.0, 5000.0)),
        );
        let (walls, v) = expand_split_segment_leaves(&moved_parent, &leaves);
        assert!(!v.is_ok(), "{v:?}");
        assert_eq!(walls.len(), 1);
        assert_eq!(walls[0].manual_deduction_m3, 0.0);
        assert!(walls[0].segment_flags.iter().any(|f| f == "回填待核对"));
    }
}
