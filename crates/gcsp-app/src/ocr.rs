//! beta.13 Windows 系统 OCR（Windows.Media.Ocr WinRT）。
//!
//! 扫描底图（图片/扫描 PDF 提取图）无矢量文字时，用系统 OCR 识别
//! 文字行及像素坐标，app 侧映射到图纸世界坐标后写入 text_items
//! （图层「OCR文字」），再走既有平法解析。OCR 结果为识别猜测，
//! 平法列表仍需人工勾选确认，不直接入表。
//!
//! 依赖：Windows 10/11 系统 OCR 引擎 + 中文 OCR 语言包（可选功能）。
//! 未安装时 TryCreate 返回错误，app 明确提示安装路径并保留手动描量。
//! 非 Windows 平台（本机 cargo test）为 stub，返回中文错误。

/// 一行 OCR 文字：内容 + 像素坐标包围盒（原点左上，y 向下）。
#[derive(Debug, Clone)]
pub struct OcrLine {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[cfg(windows)]
pub fn ocr_png(png: &[u8]) -> Result<Vec<OcrLine>, String> {
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::BitmapDecoder;
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
    use windows::core::HSTRING;
    use windows_future::{AsyncStatus, IAsyncOperation};

    // WinRT 异步阻塞等待（OCR 在后台线程跑，轮询不堵 UI）
    fn join<T: windows::core::RuntimeType>(op: IAsyncOperation<T>) -> Result<T, String> {
        loop {
            match op.Status().map_err(|e| e.to_string())? {
                AsyncStatus::Completed => return op.GetResults().map_err(|e| e.to_string()),
                AsyncStatus::Error | AsyncStatus::Canceled => {
                    return Err("系统 OCR 异步操作失败".into());
                }
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    }

    // 优先简体中文，其次用户配置文件语言
    let engine = Language::CreateLanguage(&HSTRING::from("zh-Hans"))
        .ok()
        .and_then(|l| OcrEngine::TryCreateFromLanguage(&l).ok())
        .or_else(|| OcrEngine::TryCreateFromUserProfileLanguages().ok())
        .ok_or(
            "系统 OCR 不可用：未安装中文 OCR 语言包。\
             请到 Windows 设置→时间和语言→语言和区域→中文→语言选项→\
             可选功能，安装「光学字符识别」后重试；在此之前可继续手动描量",
        )?;

    let stream = InMemoryRandomAccessStream::new().map_err(|e| e.to_string())?;
    let writer = DataWriter::CreateDataWriter(&stream).map_err(|e| e.to_string())?;
    writer.WriteBytes(png).map_err(|e| e.to_string())?;
    join(writer.StoreAsync().map_err(|e| e.to_string())?)?;
    join(writer.FlushAsync().map_err(|e| e.to_string())?)?;
    let _ = writer.DetachStream();
    stream.Seek(0).map_err(|e| e.to_string())?;
    let decoder = join(BitmapDecoder::CreateAsync(&stream).map_err(|e| e.to_string())?)?;
    let bitmap = join(
        decoder
            .GetSoftwareBitmapAsync()
            .map_err(|e| e.to_string())?,
    )?;
    // 系统 OCR 对超大图有限制（MaxImageDimension），超限时引擎报错，
    // app 侧提示缩小底图或分区域手动描量
    let result = join(engine.RecognizeAsync(&bitmap).map_err(|e| e.to_string())?)?;
    let mut out = Vec::new();
    for line in result.Lines().map_err(|e| e.to_string())? {
        let text = line.Text().map_err(|e| e.to_string())?.to_string();
        if text.trim().is_empty() {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for word in line.Words().map_err(|e| e.to_string())? {
            let r = word.BoundingRect().map_err(|e| e.to_string())?;
            x0 = x0.min(r.X as f64);
            y0 = y0.min(r.Y as f64);
            x1 = x1.max((r.X + r.Width) as f64);
            y1 = y1.max((r.Y + r.Height) as f64);
        }
        if x0 == f64::MAX {
            continue;
        }
        out.push(OcrLine {
            text,
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        });
    }
    Ok(out)
}

#[cfg(not(windows))]
pub fn ocr_png(_png: &[u8]) -> Result<Vec<OcrLine>, String> {
    Err("系统 OCR 仅 Windows 可用（Windows.Media.Ocr）".into())
}
