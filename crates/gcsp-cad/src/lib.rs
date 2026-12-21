use dxf::entities::EntityType;
use dxf::Drawing;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub enum CadPrimitive {
    Line { layer: String, x1: f64, y1: f64, x2: f64, y2: f64, color_idx: i16 },
    Polyline { layer: String, pts: Vec<(f64, f64)>, closed: bool, color_idx: i16 },
    Circle { layer: String, cx: f64, cy: f64, r: f64, color_idx: i16 },
    Arc { layer: String, cx: f64, cy: f64, r: f64, start_deg: f64, end_deg: f64, color_idx: i16 },
}

#[derive(Debug, Clone)]
pub struct ClosedRegionItem {
    pub layer: String,
    pub area_raw: f64,
    pub perimeter_raw: f64,
}

#[derive(Debug, Clone, Default)]
pub struct LayerStat {
    pub layer_name: String,
    pub entity_count: usize,
    pub total_length_raw: f64,
    pub closed_regions: Vec<ClosedRegionItem>,
    pub block_counts: BTreeMap<String, usize>,
    pub visible: bool,
}

#[derive(Debug, Clone)]
pub struct CadDocument {
    pub source_path: PathBuf,
    pub primitives: Vec<CadPrimitive>,
    pub layers: BTreeMap<String, LayerStat>,
    pub bounds: (f64, f64, f64, f64),
    pub raw_entity_count: usize,
    pub note: String,
}

fn find_oda_converter() -> Option<PathBuf> {
    for base in [r"C:\Program Files\ODA", r"C:\Program Files (x86)\ODA"] {
        if let Ok(entries) = std::fs::read_dir(Path::new(base)) {
            for entry in entries.flatten() {
                let exe = entry.path().join("ODAFileConverter.exe");
                if exe.exists() { return Some(exe); }
            }
        }
    }
    None
}

fn find_accoreconsole() -> Option<PathBuf> {
    if let Ok(entries) = std::fs::read_dir(Path::new(r"C:\Program Files\Autodesk")) {
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            let exe = entry.path().join("accoreconsole.exe");
            if exe.exists() { candidates.push(exe); }
        }
        candidates.sort();
        return candidates.pop();
    }
    None
}

pub fn convert_dwg_to_temp_dxf(dwg_path: &Path) -> Result<(PathBuf, String), String> {
    let temp_dir = std::env::temp_dir().join("gcsp_cad_cache");
    std::fs::create_dir_all(&temp_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    let stem = dwg_path.file_stem().and_then(|s| s.to_str()).unwrap_or("drawing");
    let out_dxf = temp_dir.join(format!("{stem}_converted.dxf"));
    let _ = std::fs::remove_file(&out_dxf);

    if let Some(oda_exe) = find_oda_converter() {
        let in_dir = temp_dir.join("oda_in");
        let _ = std::fs::remove_dir_all(&in_dir);
        std::fs::create_dir_all(&in_dir).ok();
        let copy_dwg = in_dir.join(dwg_path.file_name().unwrap_or_default());
        if std::fs::copy(dwg_path, &copy_dwg).is_ok() {
            let status = Command::new(&oda_exe)
                .arg(&in_dir).arg(&temp_dir).arg("ACAD2018").arg("DXF").arg("0").arg("1").status();
            let oda_out = temp_dir.join(format!("{stem}.dxf"));
            if status.map(|s| s.success()).unwrap_or(false) && oda_out.exists() {
                let _ = std::fs::rename(&oda_out, &out_dxf);
                if out_dxf.exists() {
                    return Ok((out_dxf, "通过 ODA File Converter 转换 DWG 成功".into()));
                }
            }
        }
    }

    let dwg_esc = dwg_path.to_string_lossy().replace('\'', "''");
    let dxf_esc = out_dxf.to_string_lossy().replace('\'', "''");
    let ps_script = format!(
        r#"$ErrorActionPreference = 'Stop'
$acad = $null
try {{ $acad = [Runtime.InteropServices.Marshal]::GetActiveObject('AutoCAD.Application') }} catch {{}}
if (-not $acad) {{ $acad = New-Object -ComObject AutoCAD.Application }}
$doc = $acad.Documents.Open('{dwg_esc}', $true)
$doc.SaveAs('{dxf_esc}', 61)
$doc.Close($false)
"#
    );
    if let Ok(out) = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &ps_script]).output()
    {
        if out.status.success() && out_dxf.exists() {
            return Ok((out_dxf, "通过本机 AutoCAD COM 接口转换 DWG 成功".into()));
        }
    }

    if let Some(console_exe) = find_accoreconsole() {
        let scr_path = temp_dir.join("export_dxf.scr");
        let scr_content = format!("._SAVEAS\nDXF\n16\n\"{}\"\n._QUIT\n_Y\n", out_dxf.display());
        if std::fs::write(&scr_path, scr_content).is_ok() {
            let _ = Command::new(&console_exe)
                .args(["/i", &dwg_path.to_string_lossy(), "/s", &scr_path.to_string_lossy(), "/l", "zh-CN"]).output();
            if out_dxf.exists() {
                return Ok((out_dxf, "通过 AutoCAD Core Console 转换 DWG 成功".into()));
            }
        }
    }

    Err("未能自动转换此 .dwg：请在天正/AutoCAD中打开该图纸，输入 LCZH 导出 T3/DXF(.dxf) 后再导入本软件！".into())
}

pub fn load_cad_file(path: &Path) -> Result<CadDocument, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let (dxf_path, note) = if ext == "dwg" {
        convert_dwg_to_temp_dxf(path)?
    } else if ext == "dxf" {
        (path.to_path_buf(), "直接读取标准 DXF 图纸".into())
    } else {
        return Err("仅支持导入 .dwg 或 .dxf 格式图纸".into());
    };

    let drawing = Drawing::load_file(&dxf_path)
        .map_err(|e| format!("DXF 解析失败（建议在 AutoCAD 中另存为 2013/2018 DXF）: {e}"))?;

    let mut primitives = Vec::new();
    let mut layers: BTreeMap<String, LayerStat> = BTreeMap::new();
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);

    let mut expand_pt = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x); min_y = min_y.min(y);
            max_x = max_x.max(x); max_y = max_y.max(y);
        }
    };

    let mut raw_count = 0usize;
    for entity in drawing.entities() {
        raw_count += 1;
        let layer_name = if entity.common.layer.trim().is_empty() {
            "0".to_string()
        } else {
            entity.common.layer.clone()
        };
        let color_idx = entity.common.color.index().unwrap_or(7) as i16;
        let stat = layers.entry(layer_name.clone()).or_insert_with(|| LayerStat {
            layer_name: layer_name.clone(),
            visible: true,
            ..Default::default()
        });
        stat.entity_count += 1;

        match &entity.specific {
            EntityType::Line(line) => {
                stat.total_length_raw += ((line.p2.x - line.p1.x).powi(2) + (line.p2.y - line.p1.y).powi(2)).sqrt();
                expand_pt(line.p1.x, line.p1.y);
                expand_pt(line.p2.x, line.p2.y);
                primitives.push(CadPrimitive::Line {
                    layer: layer_name, x1: line.p1.x, y1: line.p1.y, x2: line.p2.x, y2: line.p2.y, color_idx,
                });
            }
            EntityType::LwPolyline(poly) => {
                let pts: Vec<(f64, f64)> = poly.vertices.iter().map(|v| (v.x, v.y)).collect();
                if pts.len() >= 2 {
                    for &(x, y) in &pts { expand_pt(x, y); }
                    let closed = poly.is_closed();
                    let (peri, area) = calc_poly_metrics(&pts, closed);
                    stat.total_length_raw += peri;
                    if closed && area > 1e-6 {
                        stat.closed_regions.push(ClosedRegionItem { layer: layer_name.clone(), area_raw: area, perimeter_raw: peri });
                    }
                    primitives.push(CadPrimitive::Polyline { layer: layer_name, pts, closed, color_idx });
                }
            }
            EntityType::Polyline(poly) => {
                let pts: Vec<(f64, f64)> = poly.vertices().map(|v| (v.location.x, v.location.y)).collect();
                if pts.len() >= 2 {
                    for &(x, y) in &pts { expand_pt(x, y); }
                    let closed = poly.is_closed();
                    let (peri, area) = calc_poly_metrics(&pts, closed);
                    stat.total_length_raw += peri;
                    if closed && area > 1e-6 {
                        stat.closed_regions.push(ClosedRegionItem { layer: layer_name.clone(), area_raw: area, perimeter_raw: peri });
                    }
                    primitives.push(CadPrimitive::Polyline { layer: layer_name, pts, closed, color_idx });
                }
            }
            EntityType::Circle(c) => {
                expand_pt(c.center.x - c.radius, c.center.y - c.radius);
                expand_pt(c.center.x + c.radius, c.center.y + c.radius);
                let peri = 2.0 * std::f64::consts::PI * c.radius;
                let area = std::f64::consts::PI * c.radius * c.radius;
                stat.total_length_raw += peri;
                stat.closed_regions.push(ClosedRegionItem { layer: layer_name.clone(), area_raw: area, perimeter_raw: peri });
                primitives.push(CadPrimitive::Circle { layer: layer_name, cx: c.center.x, cy: c.center.y, r: c.radius, color_idx });
            }
            EntityType::Arc(a) => {
                expand_pt(a.center.x - a.radius, a.center.y - a.radius);
                expand_pt(a.center.x + a.radius, a.center.y + a.radius);
                let mut sweep = (a.end_angle - a.start_angle).rem_euclid(360.0);
                if sweep <= 0.0 { sweep = 360.0; }
                stat.total_length_raw += a.radius * sweep.to_radians();
                primitives.push(CadPrimitive::Arc {
                    layer: layer_name, cx: a.center.x, cy: a.center.y, r: a.radius,
                    start_deg: a.start_angle, end_deg: a.end_angle, color_idx,
                });
            }
            EntityType::Insert(ins) => {
                expand_pt(ins.location.x, ins.location.y);
                *stat.block_counts.entry(ins.name.clone()).or_insert(0) += 1;
            }
            _ => {}
        }
    }

    if !min_x.is_finite() || !max_x.is_finite() || (max_x - min_x).abs() < 1e-6 {
        min_x = 0.0; min_y = 0.0; max_x = 1000.0; max_y = 1000.0;
    }

    let final_note = if primitives.is_empty() && raw_count > 0 {
        format!("{note}（注意：未提取到标准几何线，若含天正代理实体，请在天正中执行 LCZH 转 T3 后再导入）")
    } else {
        note
    };

    Ok(CadDocument {
        source_path: path.to_path_buf(),
        primitives,
        layers,
        bounds: (min_x, min_y, max_x, max_y),
        raw_entity_count: raw_count,
        note: final_note,
    })
}

fn calc_poly_metrics(pts: &[(f64, f64)], closed: bool) -> (f64, f64) {
    let mut peri = 0.0;
    for w in pts.windows(2) {
        peri += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt();
    }
    let mut area = 0.0;
    if closed && pts.len() >= 3 {
        let first = pts[0];
        let last = *pts.last().unwrap();
        peri += ((first.0 - last.0).powi(2) + (first.1 - last.1).powi(2)).sqrt();
        let mut s = 0.0;
        for i in 0..pts.len() {
            let j = (i + 1) % pts.len();
            s += pts[i].0 * pts[j].1 - pts[j].0 * pts[i].1;
        }
        area = s.abs() * 0.5;
    }
    (peri, area)
}

fn aci_to_rgba(idx: i16) -> (u8, u8, u8) {
    match idx {
        1 => (240, 82, 82), 2 => (245, 210, 66), 3 => (78, 201, 110),
        4 => (78, 201, 214), 5 => (86, 156, 245), 6 => (214, 112, 214),
        8 | 9 => (145, 152, 165), _ => (220, 226, 236),
    }
}

pub fn render_cad_preview_png(
    doc: &CadDocument, out_png: &Path, width: u32, height: u32,
    zoom: f64, pan_x_frac: f64, pan_y_frac: f64,
) -> Result<(), String> {
    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("创建画布失败")?;
    pixmap.fill(tiny_skia::Color::from_rgba8(24, 28, 36, 255));

    let visible_layers: HashSet<&str> = doc.layers.iter().filter(|(_, l)| l.visible).map(|(k, _)| k.as_str()).collect();
    let (min_x, min_y, max_x, max_y) = doc.bounds;
    let span_x = (max_x - min_x).max(1.0);
    let span_y = (max_y - min_y).max(1.0);
    let pad = 28.0;
    let base_scale = ((width as f64 - 2.0 * pad) / span_x).min((height as f64 - 2.0 * pad) / span_y);
    let scale = base_scale * zoom.clamp(0.2, 25.0);

    let cx_world = (min_x + max_x) * 0.5 + pan_x_frac * span_x;
    let cy_world = (min_y + max_y) * 0.5 + pan_y_frac * span_y;
    let cx_screen = width as f64 * 0.5;
    let cy_screen = height as f64 * 0.5;

    let to_screen = |wx: f64, wy: f64| -> (f32, f32) {
        ((cx_screen + (wx - cx_world) * scale) as f32, (cy_screen - (wy - cy_world) * scale) as f32)
    };
    let stroke = tiny_skia::Stroke { width: 1.25, ..Default::default() };

    for prim in &doc.primitives {
        let (layer, color_idx) = match prim {
            CadPrimitive::Line { layer, color_idx, .. }
            | CadPrimitive::Polyline { layer, color_idx, .. }
            | CadPrimitive::Circle { layer, color_idx, .. }
            | CadPrimitive::Arc { layer, color_idx, .. } => (layer.as_str(), *color_idx),
        };
        if !visible_layers.contains(layer) { continue; }
        let (r, g, b) = aci_to_rgba(color_idx);
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(tiny_skia::Color::from_rgba8(r, g, b, 235));
        paint.anti_alias = true;

        let mut pb = tiny_skia::PathBuilder::new();
        match prim {
            CadPrimitive::Line { x1, y1, x2, y2, .. } => {
                let p1 = to_screen(*x1, *y1); let p2 = to_screen(*x2, *y2);
                pb.move_to(p1.0, p1.1); pb.line_to(p2.0, p2.1);
            }
            CadPrimitive::Polyline { pts, closed, .. } => {
                if let Some((x0, y0)) = pts.first() {
                    let p0 = to_screen(*x0, *y0); pb.move_to(p0.0, p0.1);
                    for &(x, y) in pts.iter().skip(1) { let p = to_screen(x, y); pb.line_to(p.0, p.1); }
                    if *closed { pb.close(); }
                }
            }
            CadPrimitive::Circle { cx, cy, r, .. } => {
                for i in 0..=36 {
                    let ang = (i as f64) * 2.0 * std::f64::consts::PI / 36.0;
                    let p = to_screen(cx + r * ang.cos(), cy + r * ang.sin());
                    if i == 0 { pb.move_to(p.0, p.1); } else { pb.line_to(p.0, p.1); }
                }
                pb.close();
            }
            CadPrimitive::Arc { cx, cy, r, start_deg, end_deg, .. } => {
                let mut sweep = (end_deg - start_deg).rem_euclid(360.0);
                if sweep <= 0.0 { sweep = 360.0; }
                for i in 0..=24 {
                    let ang = (start_deg + sweep * (i as f64) / 24.0).to_radians();
                    let p = to_screen(cx + r * ang.cos(), cy + r * ang.sin());
                    if i == 0 { pb.move_to(p.0, p.1); } else { pb.line_to(p.0, p.1); }
                }
            }
        }
        if let Some(path) = pb.finish() {
            pixmap.stroke_path(&path, &paint, &stroke, tiny_skia::Transform::identity(), None);
        }
    }
    pixmap.save_png(out_png).map_err(|e| format!("保存图纸预览图失败: {e}"))?;
    Ok(())
}