//! 金样端到端对照测试（评审步骤1）：DXF 进 → 几何识别 → core 自动算量 → 工程量出。
//! 两间房：外墙中心线 8×6m、内墙一道（中心线 5.76m）、墙厚 240、
//! 层高 3.0、一门 900×2100、一窗 1500×1500。
//! 理论墙体 = (33.76×3.0 − 0.9×2.1 − 1.5×1.5) × 0.24 = 23.31 m³。
//! DXF 以 mm 绘制双线墙（中心线两侧各偏移 120mm），门为弧+门扇、
//! 窗为三线簇，墙线在门窗处不断开（洞口靠公式扣减，避免双扣）。

use gcsp_cad::{GeoKind, detect_geometry_candidates, load_cad_file};
use gcsp_core::{
    AutoDoorWindowInput, AutoTakeoffInput, AutoWallInput, DoorWindowKind, ProjectDoc,
    apply_auto_takeoff,
};

fn line(s: &mut String, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64) {
    s.push_str(&format!(
        "  0\nLINE\n  8\n{layer}\n 10\n{x1}\n 20\n{y1}\n 11\n{x2}\n 21\n{y2}\n"
    ));
}

/// 双线墙：中心线 (x1,y1)-(x2,y2)，厚 t（mm），两边线各偏移 t/2。
fn wall(s: &mut String, x1: f64, y1: f64, x2: f64, y2: f64, t: f64) {
    let (dx, dy) = (x2 - x1, y2 - y1);
    let len = (dx * dx + dy * dy).sqrt();
    let (nx, ny) = (-dy / len * t / 2.0, dx / len * t / 2.0);
    line(s, "WALL", x1 + nx, y1 + ny, x2 + nx, y2 + ny);
    line(s, "WALL", x1 - nx, y1 - ny, x2 - nx, y2 - ny);
}

fn golden_dxf() -> String {
    let mut s = String::from(
        "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1015\n  9\n$INSUNITS\n 70\n4\n  0\nENDSEC\n  0\nSECTION\n  2\nTABLES\n  0\nENDSEC\n  0\nSECTION\n  2\nBLOCKS\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n",
    );
    // 外墙中心线 8000×6000，墙厚 240
    wall(&mut s, 0.0, 0.0, 8000.0, 0.0, 240.0);
    wall(&mut s, 8000.0, 0.0, 8000.0, 6000.0, 240.0);
    wall(&mut s, 8000.0, 6000.0, 0.0, 6000.0, 240.0);
    wall(&mut s, 0.0, 6000.0, 0.0, 0.0, 240.0);
    // 内墙 x=4000，中心线长 5760（6000-240）
    wall(&mut s, 4000.0, 120.0, 4000.0, 5880.0, 240.0);
    // 门 M0921：下墙 x=1000..1900，门扇线 + 900 半径弧
    line(&mut s, "DOOR", 1000.0, 0.0, 1000.0, 900.0);
    s.push_str("  0\nARC\n  8\nDOOR\n 10\n1000.0\n 20\n0.0\n 40\n900.0\n 50\n0.0\n 51\n90.0\n");
    // 窗 C1515：上墙 x=5000..6500 三线簇（间距 60）
    for dy in [-60.0, 0.0, 60.0] {
        line(&mut s, "WINDOW", 5000.0, 6000.0 + dy, 6500.0, 6000.0 + dy);
    }
    s.push_str("  0\nENDSEC\n  0\nEOF\n");
    s
}

#[test]
fn golden_dxf_to_quantities() {
    let path = std::env::temp_dir().join("gcsp_golden_two_rooms.dxf");
    std::fs::write(&path, golden_dxf()).unwrap();
    let cad = load_cad_file(&path).expect("load golden dxf");
    let _ = std::fs::remove_file(&path);
    let cands = detect_geometry_candidates(&cad);
    for c in &cands {
        eprintln!(
            "cand {:?} conf={:.2} len={:.3} width={:.3} area={:.3} layer={}",
            c.kind, c.confidence, c.length_m, c.width_m, c.area_m2, c.layer
        );
    }
    // 与 app 相同映射：默认勾选阈值 0.60
    let mut input = AutoTakeoffInput::default();
    for c in cands.iter().filter(|c| c.confidence >= 0.60) {
        match c.kind {
            GeoKind::Wall => input.walls.push(AutoWallInput::new(c.length_m, c.width_m)),
            GeoKind::Door => input.door_windows.push(AutoDoorWindowInput::new(
                DoorWindowKind::Door,
                c.length_m,
                2.1,
                1,
            )),
            GeoKind::Window => input.door_windows.push(AutoDoorWindowInput::new(
                DoorWindowKind::Window,
                c.length_m,
                1.5,
                1,
            )),
            GeoKind::Column => {}
        }
    }
    let centerline: f64 = input.walls.iter().map(|w| w.centerline_length_m).sum();
    eprintln!("wall centerline total = {centerline:.3} m (theory 33.76)");
    let mut doc = ProjectDoc::default();
    let out = apply_auto_takeoff(&mut doc, &input).expect("auto takeoff");
    eprintln!(
        "wall volume = {:.4} m3 (theory 23.3136), doors={} windows={}",
        out.wall_volume_m3, out.door_count, out.window_count
    );
    assert_eq!(out.door_count, 1, "门应 1 樘");
    assert_eq!(out.window_count, 1, "窗应 1 樘");
    // 中心线不得双倍（图层总长路径曾 +95%）；几何重叠段允许转角缺口偏差
    assert!(
        (centerline - 33.76).abs() < 0.01,
        "中心线 {centerline:.3} != 理论 33.76"
    );
    assert!(
        (out.wall_volume_m3 - 23.3136).abs() < 0.01,
        "墙体积 {:.4} != 理论 23.3136",
        out.wall_volume_m3
    );
}
