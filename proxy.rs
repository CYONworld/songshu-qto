//! 天正等自定义实体的代理图形（proxy graphics）提取。
//!
//! DWG 内置转换（acadrust）与 DXF 直接导入（dxf crate 的
//! `ProxyEntity.graphics_data_string`，组码 310）都携带同一格式的
//! 代理图形元文件：实体本身是墙/门窗等自定义对象，无插件时不产生
//! 标准几何，但其缓存的预览图形里有多段线轮廓与文字。本模块把其中
//! 可解码的部分提取为标准多段线/文字，使其可计量、可定位：
//! - `Unknown { record_type: 6 }`（type-6 profile）：payload 为
//!   `u32 count` + count 个 XYZ `f64`（小端），即一条多段线轮廓；
//!   首尾重合时判闭合环（面积可计入闭合环取量）。
//! - `UnicodeText`（type 36）：文字内容 + 插入点 + 字高。
//! 其余 record 类型（填充、圆弧、属性等）暂不解码，调用方据此把
//! 对应构件类型记入 `proxy_lost_types` 并提示 LCZH 转 T3。
//!
//! 提取出的图元图层名加后缀 [`PROXY_EXTRACTED_LAYER_SUFFIX`]，
//! 既标明来源（可审计），又保留原图层名供图层分类（WALL/墙体等）。

use acadrust::entities::{ProxyGraphicRecord, ProxyGraphics};
use serde::{Deserialize, Serialize};

/// 代理图形提取图元的图层后缀，如 `WALL-代理提取`。
pub const PROXY_EXTRACTED_LAYER_SUFFIX: &str = "-代理提取";

/// type-6 profile 单条多段线点数上限，防损坏数据爆炸。
const MAX_PROFILE_POINTS: usize = 100_000;

/// 一条从代理图形提取出的标准图元（图纸原始坐标）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ExtractedProxyGraphic {
    Polyline {
        layer: String,
        pts: Vec<(f64, f64)>,
        closed: bool,
    },
    Text {
        layer: String,
        text: String,
        x: f64,
        y: f64,
        height: f64,
    },
}

/// DWG 内置转换的代理提取结果，经旁路文件传给 load 流程合并进诊断：
/// 注入 DXF 的多段线/文字会被正常解析，若 load 再从 DXF 代理实体
/// 重复提取就会双份计量，故用旁路文件告知「已提取、勿重复」，
/// 同时带回仍丢失的构件类型（DXF 侧无法按类对应代理实体）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct ProxyExtractionSidecar {
    /// 提取出的图形条数（多段线 + 文字）
    pub extracted_count: usize,
    /// 成功提取至少一条图形的自定义实体数
    pub extracted_entities: usize,
    /// 未能提取的自定义实体数
    pub lost_entities: usize,
    /// 仍丢失的构件类型名（中文映射，见 [`tangent_class_label`]）
    pub lost_types: Vec<String>,
}

/// 解码 type-6 profile payload：`u32 count` + count 个 XYZ f64（小端）。
/// 返回 XY 点列（Z 丢弃，平面取量）；count 越界、数据截断或含非有限
/// 坐标时返回 None（整条放弃，不产生半截几何）。
pub(crate) fn decode_type6_profile(data: &[u8]) -> Option<Vec<(f64, f64)>> {
    let count = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
    if !(2..=MAX_PROFILE_POINTS).contains(&count) {
        return None;
    }
    let needed = 4usize.checked_add(count.checked_mul(24)?)?;
    if needed > data.len() {
        return None;
    }
    let mut pts = Vec::with_capacity(count);
    for i in 0..count {
        let off = 4 + i * 24;
        let x = f64::from_le_bytes(data[off..off + 8].try_into().ok()?);
        let y = f64::from_le_bytes(data[off + 8..off + 16].try_into().ok()?);
        let z = f64::from_le_bytes(data[off + 16..off + 24].try_into().ok()?);
        if !x.is_finite() || !y.is_finite() || !z.is_finite() {
            return None;
        }
        pts.push((x, y));
    }
    Some(pts)
}

/// 点列首尾重合（相对容差）时判闭合，并去掉重复的末点。
fn close_profile(mut pts: Vec<(f64, f64)>) -> (Vec<(f64, f64)>, bool) {
    if pts.len() >= 4 {
        let (fx, fy) = pts[0];
        let (lx, ly) = *pts.last().unwrap();
        let span = pts.iter().fold(0.0f64, |m, &(x, y)| {
            m.max((x - fx).abs()).max((y - fy).abs())
        });
        let tol = (span * 1e-9).max(1e-9);
        if (lx - fx).abs() <= tol && (ly - fy).abs() <= tol {
            pts.pop();
            if pts.len() >= 3 {
                return (pts, true);
            }
        }
    }
    (pts, false)
}

/// 从一段代理图形字节（DWG `common.graphic_data` 或 DXF 组码 310
/// 拼接的 `graphics_data_string`）提取多段线/文字。
/// `layer` 为原实体图层，提取图元图层 = 原图层 + 后缀。
/// 字节不是合法代理图形元文件时返回空（调用方记为丢失）。
pub(crate) fn decode_proxy_graphics(data: &[u8], layer: &str) -> Vec<ExtractedProxyGraphic> {
    let Some(graphics) = ProxyGraphics::decode(data) else {
        return Vec::new();
    };
    let out_layer = format!("{layer}{PROXY_EXTRACTED_LAYER_SUFFIX}");
    let mut out = Vec::new();
    for record in graphics.records {
        match record {
            ProxyGraphicRecord::Unknown {
                record_type: 6,
                data,
            } => {
                if let Some(pts) = decode_type6_profile(&data) {
                    let (pts, closed) = close_profile(pts);
                    if pts.len() >= 2 {
                        out.push(ExtractedProxyGraphic::Polyline {
                            layer: out_layer.clone(),
                            pts,
                            closed,
                        });
                    }
                }
            }
            ProxyGraphicRecord::UnicodeText(t) => {
                let text = t.text.trim().to_string();
                if !text.is_empty() && t.position.x.is_finite() && t.position.y.is_finite() {
                    out.push(ExtractedProxyGraphic::Text {
                        layer: out_layer.clone(),
                        text,
                        x: t.position.x,
                        y: t.position.y,
                        height: if t.height.is_finite() && t.height > 0.0 {
                            t.height
                        } else {
                            1.0
                        },
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// 天正/专业软件自定义类名 -> 中文构件类型名（诊断文案用）。
/// 识别不到时原样返回类名。匹配顺序注意复合词在前
/// （CURTAINWALL 幕墙先于 WALL 墙体、DOORWINDOW 门窗先于 DOOR）。
pub fn tangent_class_label(record_name: &str) -> String {
    let up = record_name.trim().to_ascii_uppercase();
    // 去掉常见前缀后匹配关键词，避免 TCH_/TDB 前缀干扰
    let key = up
        .strip_prefix("TCH_")
        .or_else(|| up.strip_prefix("TDB"))
        .unwrap_or(&up);
    let label = if key.contains("CURTAIN") {
        "幕墙"
    } else if key.contains("DOORWINDOW") || key.contains("WINDOWDOOR") {
        "门窗"
    } else if key.contains("WALL") {
        "墙体"
    } else if key.contains("WINDOW") {
        "窗"
    } else if key.contains("DOOR") {
        "门"
    } else if key.contains("COLUMN") || key == "COL" || key.starts_with("COL_") {
        "柱子"
    } else if key.contains("BEAM") {
        "梁"
    } else if key.contains("SLAB") || key.contains("FLOOR") {
        "楼板"
    } else if key.contains("STAIR") {
        "楼梯"
    } else if key.contains("ROOF") {
        "屋顶"
    } else if key.contains("SPACE") || key.contains("ROOM") {
        "房间/空间"
    } else if key.contains("DIMENSION") || key.starts_with("DIM") {
        "标注尺寸"
    } else if key.contains("AXIS") || key.contains("GRID") {
        "轴线"
    } else if key.contains("RAILING") || key.contains("RAIL") {
        "栏杆"
    } else if key.contains("ELEVATOR") || key.contains("LIFT") {
        "电梯"
    } else if key.contains("BALCONY") {
        "阳台"
    } else if key.contains("OPENING") || key.contains("HOLE") {
        "洞口"
    } else if key.contains("ELEVATION") {
        "标高"
    } else if key.contains("SECTION") {
        "剖面"
    } else if key.contains("LEADER") {
        "引注"
    } else if key.contains("TEXT") {
        "文字"
    } else if key.contains("REBAR") || key.contains("STEEL") {
        "钢筋"
    } else if key.contains("FOUNDATION") || key.contains("PILE") {
        "基础"
    } else if key.contains("PIPE") {
        "管道"
    } else if key.contains("DUCT") {
        "风管"
    } else if key.contains("HATCH") {
        "填充"
    } else if key.contains("TITLE") || key.contains("FRAME") {
        "图框"
    } else {
        return record_name.trim().to_string();
    };
    format!("{label}({})", record_name.trim())
}

/// 类名列表 -> 去重后的中文构件类型名列表（保持首次出现顺序）。
pub(crate) fn lost_type_labels<'a>(record_names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in record_names {
        let label = tangent_class_label(name);
        if !label.is_empty() && !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::entities::ProxyUnicodeText;
    use acadrust::types::Vector3;

    fn type6_payload(pts: &[(f64, f64, f64)]) -> Vec<u8> {
        let mut data = (pts.len() as u32).to_le_bytes().to_vec();
        for &(x, y, z) in pts {
            data.extend_from_slice(&x.to_le_bytes());
            data.extend_from_slice(&y.to_le_bytes());
            data.extend_from_slice(&z.to_le_bytes());
        }
        data
    }

    #[test]
    fn decode_type6_profile_points() {
        let data = type6_payload(&[(0.0, 0.0, 0.0), (3600.0, 0.0, 0.0), (3600.0, 240.0, 10.0)]);
        let pts = decode_type6_profile(&data).expect("decode");
        assert_eq!(pts, vec![(0.0, 0.0), (3600.0, 0.0), (3600.0, 240.0)]);
        // 截断 / count 过大 / 非有限坐标 -> None，不产生半截几何
        assert!(decode_type6_profile(&data[..data.len() - 8]).is_none());
        let mut bad = type6_payload(&[(0.0, 0.0, 0.0), (f64::NAN, 1.0, 0.0)]);
        assert!(decode_type6_profile(&bad).is_none());
        bad[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_type6_profile(&bad).is_none());
        assert!(decode_type6_profile(&[]).is_none());
        // 单点不成线
        assert!(decode_type6_profile(&type6_payload(&[(1.0, 2.0, 0.0)])).is_none());
    }

    #[test]
    fn decode_proxy_graphics_polyline_closed_and_text() {
        // 构造完整代理图形元文件：闭合矩形 type-6 + UnicodeText + 无关记录
        let graphics = ProxyGraphics {
            records: vec![
                ProxyGraphicRecord::Unknown {
                    record_type: 6,
                    data: type6_payload(&[
                        (0.0, 0.0, 0.0),
                        (400.0, 0.0, 0.0),
                        (400.0, 400.0, 0.0),
                        (0.0, 400.0, 0.0),
                        (0.0, 0.0, 0.0),
                    ]),
                },
                ProxyGraphicRecord::UnicodeText(ProxyUnicodeText {
                    position: Vector3::new(100.0, 200.0, 0.0),
                    normal: Vector3::new(0.0, 0.0, 1.0),
                    direction: Vector3::new(1.0, 0.0, 0.0),
                    height: 250.0,
                    width_factor: 0.8,
                    oblique_angle: 0.0,
                    text: "KZ1".into(),
                }),
                ProxyGraphicRecord::FillOff,
                ProxyGraphicRecord::Unknown {
                    record_type: 99,
                    data: vec![1, 2, 3],
                },
            ],
        };
        let bytes = graphics.encode().expect("encode");
        let out = decode_proxy_graphics(&bytes, "COLUMN");
        assert_eq!(out.len(), 2, "{out:?}");
        match &out[0] {
            ExtractedProxyGraphic::Polyline { layer, pts, closed } => {
                assert_eq!(layer, "COLUMN-代理提取");
                assert!(*closed, "首尾重合应判闭合");
                assert_eq!(pts.len(), 4, "重复末点应去掉");
            }
            other => panic!("expected polyline, got {other:?}"),
        }
        match &out[1] {
            ExtractedProxyGraphic::Text {
                layer,
                text,
                x,
                y,
                height,
            } => {
                assert_eq!(layer, "COLUMN-代理提取");
                assert_eq!(text, "KZ1");
                assert_eq!((*x, *y, *height), (100.0, 200.0, 250.0));
            }
            other => panic!("expected text, got {other:?}"),
        }
        // 非法字节 -> 空，不 panic
        assert!(decode_proxy_graphics(&[0u8; 3], "WALL").is_empty());
        assert!(decode_proxy_graphics(&[], "WALL").is_empty());
    }

    #[test]
    fn tangent_class_label_mapping() {
        assert_eq!(tangent_class_label("TCH_WALL"), "墙体(TCH_WALL)");
        assert_eq!(tangent_class_label("TCH_DOOR"), "门(TCH_DOOR)");
        assert_eq!(tangent_class_label("TCH_WINDOW"), "窗(TCH_WINDOW)");
        assert_eq!(
            tangent_class_label("TCH_CURTAINWALL"),
            "幕墙(TCH_CURTAINWALL)"
        );
        assert_eq!(tangent_class_label("TDbColumn"), "柱子(TDbColumn)");
        assert_eq!(
            tangent_class_label("TCH_DIMENSION2"),
            "标注尺寸(TCH_DIMENSION2)"
        );
        assert_eq!(tangent_class_label("MY_CUSTOM"), "MY_CUSTOM");
        let labels = lost_type_labels(["TCH_WALL", "TCH_WALL", "TCH_DOOR"]);
        assert_eq!(labels, vec!["墙体(TCH_WALL)", "门(TCH_DOOR)"]);
    }
}
