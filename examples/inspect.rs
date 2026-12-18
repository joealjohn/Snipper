//! Decodes a whole recording and prints what is in it, to check the recorder's output.
//!   cargo run --release --example inspect -- video.mp4 [frame.bmp at_seconds]
use windows::core::*;
use windows::Win32::Media::MediaFoundation::*;

fn main() -> Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let at = a.get(3).and_then(|s| s.parse::<f64>().ok()).unwrap_or(1.0);
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.unwrap();
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let open = || MFCreateSourceReaderFromURL(&HSTRING::from(a[1].as_str()), &attrs);
        video(&open()?, a.get(2), at)?;
        audio(&open()?)
    }
}

unsafe fn select(r: &IMFSourceReader, stream: u32, major: &GUID, sub: &GUID) -> Result<IMFMediaType> {
    r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
    r.SetStreamSelection(stream, true)?;
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, major)?;
    t.SetGUID(&MF_MT_SUBTYPE, sub)?;
    r.SetCurrentMediaType(stream, None, &t)?;
    r.GetCurrentMediaType(stream)
}

/// Calls `f(time in seconds, bytes)` for every decoded sample.
unsafe fn each(r: &IMFSourceReader, stream: u32, mut f: impl FnMut(f64, &[u8])) -> Result<()> {
    loop {
        let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
        r.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;
        if let Some(s) = sample {
            let b = s.ConvertToContiguousBuffer()?;
            let (mut p, mut n) = (std::ptr::null_mut(), 0);
            b.Lock(&mut p, None, Some(&mut n))?;
            f(time as f64 / 1e7, std::slice::from_raw_parts(p, n as usize));
            b.Unlock()?;
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok(());
        }
    }
}

unsafe fn video(r: &IMFSourceReader, out: Option<&String>, at: f64) -> Result<()> {
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let t = select(r, stream, &MFMediaType_Video, &MFVideoFormat_RGB32)?;
    let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
    let (w, h) = ((size >> 32) as i32, size as u32 as i32);
    let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w * 4, |s| s as i32);
    let (mut n, mut last, mut gap, mut saved) = (0, 0.0, 0f64, false);
    each(r, stream, |time, data| {
        if n > 0 {
            gap = gap.max(time - last);
        }
        (n, last) = (n + 1, time);
        if let Some(p) = out.filter(|_| !saved && time >= at) {
            // BMP: a negative height means top-down rows.
            let rows = if stride < 0 { h } else { -h };
            let size = (w * h * 4) as usize;
            let mut f = b"BM".to_vec();
            for v in [54 + size as i32, 0, 54, 40, w, rows, 1 | 32 << 16, 0, size as i32, 0, 0, 0, 0] {
                f.extend(v.to_le_bytes());
            }
            f.extend(&data[..size]);
            std::fs::write(p, f).unwrap();
            saved = true;
        }
    })?;
    println!("video {w}x{h} stride {stride}: {n} frames, last at {last:.3}s, longest gap {:.1} ms", gap * 1000.0);
    Ok(())
}

unsafe fn audio(r: &IMFSourceReader) -> Result<()> {
    let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    let Ok(t) = select(r, stream, &MFMediaType_Audio, &MFAudioFormat_Float) else {
        println!("audio: none");
        return Ok(());
    };
    let (rate, ch) = (t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?, t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize);
    let mut left: Vec<f32> = vec![];
    each(r, stream, |_, data| left.extend(data.chunks_exact(4 * ch).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))))?;
    println!("audio {rate} Hz, {ch} channels, {:.3}s", left.len() as f64 / rate as f64);
    for (i, c) in left.chunks(rate as usize / 4).enumerate() {
        let rms = (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt();
        let crossings = c.windows(2).filter(|p| p[0] < 0.0 && p[1] >= 0.0).count();
        println!("  {:.2}s  rms {rms:.4}  ~{:.0} Hz", i as f64 / 4.0, crossings as f64 * rate as f64 / c.len() as f64);
    }
    Ok(())
}
