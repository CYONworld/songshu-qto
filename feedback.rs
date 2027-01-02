//! 学习反馈：记录用户对几何候选的勾选/取消（类型 + 置信度 + 接受与否），
//! 按类别接受率调整「默认勾选阈值」——接受率高说明识别可信、阈值下调
//! （更多候选默认勾选），接受率低则阈值上调（更保守）。阈值调整为纯函数
//! [`adjust_threshold`]，带样本量门槛与上下限保护，不会因少量反馈漂移失控。
//!
//! 持久化：[`FeedbackStore`] 全字段 serde default，旧文件/空 JSON 可直接
//! 加载；界面可把它存入工程文件或独立设置文件，本模块不绑定存储位置。

use serde::{Deserialize, Serialize};

/// 默认勾选阈值（与几何候选「高置信 ≥0.8 可默认勾选」口径一致）。
pub const DEFAULT_CHECK_THRESHOLD: f64 = 0.8;
/// 阈值下限：再可信也不低于此（低置信噪声仍须人工看）。
pub const MIN_CHECK_THRESHOLD: f64 = 0.5;
/// 阈值上限：再不可信也不高于此（极高置信仍可默认勾选）。
pub const MAX_CHECK_THRESHOLD: f64 = 0.95;
/// 参与阈值调整的最少样本数；不足时保持基准阈值。
pub const MIN_FEEDBACK_SAMPLES: usize = 5;
/// 单次调整最大幅度，避免接受率极端时阈值跳变。
pub const MAX_THRESHOLD_SHIFT: f64 = 0.10;
/// 记录上限（超出丢最旧），防工程文件无限膨胀。
pub const MAX_FEEDBACK_RECORDS: usize = 5000;

/// 候选类别（与 gcsp-cad GeoKind 标签对应，core 不依赖 cad 故自有枚举；
/// 梁为构件汇总类别一并纳入）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
pub enum CandidateKind {
    Wall,
    Column,
    Beam,
    Door,
    Window,
    DoorWindow,
    #[default]
    Other,
}

impl CandidateKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Wall => "墙体",
            Self::Column => "柱子",
            Self::Beam => "梁",
            Self::Door => "门",
            Self::Window => "窗",
            Self::DoorWindow => "门窗",
            Self::Other => "其他",
        }
    }

    /// 由候选标签/类别名推断（兼容 cad 的「墙体/柱子/门/窗」与图层名）。
    pub fn from_label(s: &str) -> Self {
        let t = s.trim();
        let upper = t.to_ascii_uppercase();
        if t.contains("门窗") || upper.contains("DOORWINDOW") {
            Self::DoorWindow
        } else if t.contains('墙') || upper.contains("WALL") {
            Self::Wall
        } else if t.contains('柱') || upper.contains("COLUMN") {
            Self::Column
        } else if t.contains('梁') || upper.contains("BEAM") {
            Self::Beam
        } else if t.contains('门') || upper.contains("DOOR") {
            Self::Door
        } else if t.contains('窗') || upper.contains("WINDOW") {
            Self::Window
        } else {
            Self::Other
        }
    }

    pub fn all() -> [CandidateKind; 7] {
        [
            Self::Wall,
            Self::Column,
            Self::Beam,
            Self::Door,
            Self::Window,
            Self::DoorWindow,
            Self::Other,
        ]
    }
}

/// 一条勾选反馈：用户对某个几何候选的最终决定。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct CandidateFeedback {
    /// 候选稳定标识（图纸 id + 候选序号/中心坐标等，由界面生成）；
    /// 非空时同一候选重复勾选只保留最后一次决定，不重复计数。
    #[serde(default)]
    pub candidate_id: String,
    #[serde(default)]
    pub kind: CandidateKind,
    /// 候选置信度 0..=1（记录时钳制；非有限值记 0）
    #[serde(default)]
    pub confidence: f64,
    /// true = 用户勾选接受；false = 取消/拒绝
    #[serde(default)]
    pub accepted: bool,
    #[serde(default)]
    pub drawing_id: String,
    #[serde(default)]
    pub layer: String,
    /// 候选可读标签（审计/排查误判用）
    #[serde(default)]
    pub label: String,
    /// 记录时间（界面填 ISO 字符串；core 不取系统时钟，保持纯函数可测）
    #[serde(default)]
    pub recorded_at: String,
}

impl CandidateFeedback {
    pub fn new(kind: CandidateKind, confidence: f64, accepted: bool) -> Self {
        Self {
            kind,
            confidence: sanitize_confidence(confidence),
            accepted,
            ..Default::default()
        }
    }
}

fn sanitize_confidence(c: f64) -> f64 {
    if c.is_finite() {
        c.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn default_base_threshold() -> f64 {
    DEFAULT_CHECK_THRESHOLD
}

/// 反馈库：记录 + 基准阈值。全字段 serde default，`{}` 即可加载。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeedbackStore {
    #[serde(default)]
    pub records: Vec<CandidateFeedback>,
    /// 基准默认勾选阈值（用户/界面设定，接受率在此基础上微调）
    #[serde(default = "default_base_threshold")]
    pub base_threshold: f64,
}

impl Default for FeedbackStore {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            base_threshold: DEFAULT_CHECK_THRESHOLD,
        }
    }
}

/// 一类（或全部）候选的反馈统计。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FeedbackStats {
    pub total: usize,
    pub accepted: usize,
    pub rejected: usize,
    /// 接受率；无样本为 None
    pub acceptance_rate: Option<f64>,
    /// 被接受候选的平均置信度；无为 None
    pub avg_confidence_accepted: Option<f64>,
    /// 被拒绝候选的平均置信度；无为 None
    pub avg_confidence_rejected: Option<f64>,
}

/// 阈值调整纯函数：样本不足（< [`MIN_FEEDBACK_SAMPLES`]）或接受率
/// 缺失/非有限时返回钳制后的基准阈值；否则以 0.70 接受率为中性点
/// 线性微调（接受率 1.0 → -0.075，0.0 → +0.10 封顶），结果钳制在
/// [[`MIN_CHECK_THRESHOLD`], [`MAX_CHECK_THRESHOLD`]]。
pub fn adjust_threshold(base: f64, acceptance_rate: Option<f64>, sample_count: usize) -> f64 {
    let base = if base.is_finite() {
        base.clamp(MIN_CHECK_THRESHOLD, MAX_CHECK_THRESHOLD)
    } else {
        DEFAULT_CHECK_THRESHOLD
    };
    let Some(rate) = acceptance_rate.filter(|r| r.is_finite()) else {
        return base;
    };
    if sample_count < MIN_FEEDBACK_SAMPLES {
        return base;
    }
    let rate = rate.clamp(0.0, 1.0);
    let shift = ((0.70 - rate) * 0.25).clamp(-MAX_THRESHOLD_SHIFT, MAX_THRESHOLD_SHIFT);
    (base + shift).clamp(MIN_CHECK_THRESHOLD, MAX_CHECK_THRESHOLD)
}

/// 候选是否默认勾选：置信度有限且达到阈值（阈值先钳制到保护区间）。
pub fn should_default_check(confidence: f64, threshold: f64) -> bool {
    if !confidence.is_finite() {
        return false;
    }
    let t = if threshold.is_finite() {
        threshold.clamp(MIN_CHECK_THRESHOLD, MAX_CHECK_THRESHOLD)
    } else {
        DEFAULT_CHECK_THRESHOLD
    };
    confidence >= t
}

impl FeedbackStore {
    pub fn from_json_str(txt: &str) -> Result<Self, String> {
        serde_json::from_str::<FeedbackStore>(txt)
            .map_err(|e| format!("无法识别的反馈数据格式: {e}"))
    }

    pub fn to_json_string(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| format!("反馈数据序列化失败: {e}"))
    }

    /// 记录一次勾选/取消。`candidate_id` 非空且已有同 id 记录时
    /// 覆盖为最新决定（同一候选反复勾选不重复计数）；超出上限丢最旧。
    pub fn record(&mut self, mut feedback: CandidateFeedback) {
        feedback.confidence = sanitize_confidence(feedback.confidence);
        let id = feedback.candidate_id.trim().to_string();
        if !id.is_empty() {
            if let Some(existing) = self
                .records
                .iter_mut()
                .find(|r| r.candidate_id.trim() == id)
            {
                *existing = feedback;
                return;
            }
        }
        self.records.push(feedback);
        if self.records.len() > MAX_FEEDBACK_RECORDS {
            let excess = self.records.len() - MAX_FEEDBACK_RECORDS;
            self.records.drain(..excess);
        }
    }

    /// 便捷记录：类型 + 置信度 + 接受与否（+ 候选 id，可空）。
    pub fn record_toggle(
        &mut self,
        candidate_id: impl Into<String>,
        kind: CandidateKind,
        confidence: f64,
        accepted: bool,
    ) {
        self.record(CandidateFeedback {
            candidate_id: candidate_id.into(),
            ..CandidateFeedback::new(kind, confidence, accepted)
        });
    }

    /// 统计：kind 为 None 时统计全部类别。
    pub fn stats(&self, kind: Option<CandidateKind>) -> FeedbackStats {
        let mut total = 0usize;
        let mut accepted = 0usize;
        let (mut conf_acc, mut conf_rej) = (0.0f64, 0.0f64);
        for r in &self.records {
            if kind.is_some_and(|k| r.kind != k) {
                continue;
            }
            total += 1;
            if r.accepted {
                accepted += 1;
                conf_acc += sanitize_confidence(r.confidence);
            } else {
                conf_rej += sanitize_confidence(r.confidence);
            }
        }
        let rejected = total - accepted;
        FeedbackStats {
            total,
            accepted,
            rejected,
            acceptance_rate: (total > 0).then(|| accepted as f64 / total as f64),
            avg_confidence_accepted: (accepted > 0).then(|| conf_acc / accepted as f64),
            avg_confidence_rejected: (rejected > 0).then(|| conf_rej / rejected as f64),
        }
    }

    pub fn acceptance_rate(&self, kind: Option<CandidateKind>) -> Option<f64> {
        self.stats(kind).acceptance_rate
    }

    /// 某类别当前默认勾选阈值：该类别样本足够时按其接受率调整，
    /// 否则退回全部类别接受率，再不足则用基准阈值。
    pub fn threshold_for(&self, kind: CandidateKind) -> f64 {
        let own = self.stats(Some(kind));
        if own.total >= MIN_FEEDBACK_SAMPLES {
            return adjust_threshold(self.base_threshold, own.acceptance_rate, own.total);
        }
        let all = self.stats(None);
        adjust_threshold(self.base_threshold, all.acceptance_rate, all.total)
    }

    /// 候选在当前反馈下是否默认勾选。
    pub fn should_default_check(&self, kind: CandidateKind, confidence: f64) -> bool {
        should_default_check(confidence, self.threshold_for(kind))
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjust_threshold_pure_function_bounds() {
        // 无样本/样本不足/接受率缺失：保持基准（钳制后）
        assert_eq!(adjust_threshold(0.8, None, 100), 0.8);
        assert_eq!(adjust_threshold(0.8, Some(1.0), 4), 0.8);
        assert_eq!(adjust_threshold(0.8, Some(f64::NAN), 100), 0.8);
        // 接受率 1.0 -> 下调 0.075；0.7 中性；0.0 -> 上调封顶 0.10
        assert!((adjust_threshold(0.8, Some(1.0), 20) - 0.725).abs() < 1e-9);
        assert!((adjust_threshold(0.8, Some(0.7), 20) - 0.8).abs() < 1e-9);
        assert!((adjust_threshold(0.8, Some(0.0), 20) - 0.9).abs() < 1e-9);
        // 上下限保护：基准本身越界先钳制，结果不越界
        assert_eq!(adjust_threshold(0.1, Some(1.0), 20), MIN_CHECK_THRESHOLD);
        assert_eq!(adjust_threshold(0.99, Some(0.0), 20), MAX_CHECK_THRESHOLD);
        assert_eq!(adjust_threshold(f64::NAN, None, 0), DEFAULT_CHECK_THRESHOLD);
        // 接受率越界钳制
        assert!((adjust_threshold(0.8, Some(2.0), 20) - 0.725).abs() < 1e-9);

        assert!(should_default_check(0.8, 0.8));
        assert!(!should_default_check(0.79, 0.8));
        assert!(!should_default_check(f64::NAN, 0.8));
        assert!(should_default_check(0.96, 0.99), "阈值钳制到上限 0.95");
    }

    #[test]
    fn record_toggle_dedupes_and_stats() {
        let mut store = FeedbackStore::default();
        for i in 0..8 {
            store.record_toggle(format!("D01_C{i}"), CandidateKind::Wall, 0.9, true);
        }
        for i in 8..10 {
            store.record_toggle(format!("D01_C{i}"), CandidateKind::Wall, 0.55, false);
        }
        // 同一候选改主意：覆盖不新增
        store.record_toggle("D01_C0", CandidateKind::Wall, 0.9, false);
        let stats = store.stats(Some(CandidateKind::Wall));
        assert_eq!(stats.total, 10);
        assert_eq!(stats.accepted, 7);
        assert_eq!(stats.rejected, 3);
        assert!((stats.acceptance_rate.unwrap() - 0.7).abs() < 1e-9);
        assert!((stats.avg_confidence_accepted.unwrap() - 0.9).abs() < 1e-9);
        // 接受率 0.7 中性：阈值保持基准
        assert!((store.threshold_for(CandidateKind::Wall) - 0.8).abs() < 1e-9);
        assert!(store.should_default_check(CandidateKind::Wall, 0.85));
        assert!(!store.should_default_check(CandidateKind::Wall, 0.75));
        // 无样本类别退回全部类别接受率
        assert!((store.threshold_for(CandidateKind::Door) - 0.8).abs() < 1e-9);
        assert_eq!(store.stats(Some(CandidateKind::Door)).acceptance_rate, None);
    }

    #[test]
    fn threshold_moves_with_acceptance_per_kind() {
        let mut store = FeedbackStore::default();
        // 门候选全被接受 -> 门阈值下调；窗候选全被拒绝 -> 窗阈值上调
        for i in 0..10 {
            store.record_toggle(format!("door{i}"), CandidateKind::Door, 0.75, true);
            store.record_toggle(format!("win{i}"), CandidateKind::Window, 0.85, false);
        }
        assert!((store.threshold_for(CandidateKind::Door) - 0.725).abs() < 1e-9);
        assert!((store.threshold_for(CandidateKind::Window) - 0.9).abs() < 1e-9);
        assert!(store.should_default_check(CandidateKind::Door, 0.73));
        assert!(!store.should_default_check(CandidateKind::Window, 0.85));
    }

    #[test]
    fn serde_defaults_and_roundtrip() {
        // 旧/空数据：全字段 default
        let empty = FeedbackStore::from_json_str("{}").unwrap();
        assert!(empty.records.is_empty());
        assert_eq!(empty.base_threshold, DEFAULT_CHECK_THRESHOLD);
        let partial =
            FeedbackStore::from_json_str(r#"{"records":[{"kind":"Door","accepted":true}]}"#)
                .unwrap();
        assert_eq!(partial.records[0].kind, CandidateKind::Door);
        assert_eq!(partial.records[0].confidence, 0.0);
        assert_eq!(partial.base_threshold, DEFAULT_CHECK_THRESHOLD);

        let mut store = FeedbackStore {
            base_threshold: 0.75,
            ..Default::default()
        };
        store.record(CandidateFeedback {
            candidate_id: "D01_C1".into(),
            drawing_id: "D01".into(),
            layer: "WALL".into(),
            label: "墙体候选".into(),
            recorded_at: "2026-12-25T23:00:00+08:00".into(),
            ..CandidateFeedback::new(CandidateKind::Wall, 1.7, true) // 置信度钳制到 1
        });
        assert_eq!(store.records[0].confidence, 1.0);
        let back = FeedbackStore::from_json_str(&store.to_json_string().unwrap()).unwrap();
        assert_eq!(back, store);

        assert_eq!(CandidateKind::from_label("墙体"), CandidateKind::Wall);
        assert_eq!(CandidateKind::from_label("柱子"), CandidateKind::Column);
        assert_eq!(CandidateKind::from_label("门窗"), CandidateKind::DoorWindow);
        assert_eq!(CandidateKind::from_label("轴线"), CandidateKind::Other);
    }
}
