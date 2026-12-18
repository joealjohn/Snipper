//! Screen recorder: Windows Graphics Capture -> Media Foundation H.264/AAC in an MP4.
//! Frames stay on the GPU; audio (system output and/or microphone) comes from WASAPI.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::core::*;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Performance::*;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

const SEC: i64 = 10_000_000; // Media Foundation time unit: 100 ns
const RATE: i64 = 48_000;
/// Audio is written this far behind real time so that late packets still land in place.
const AUDIO_DELAY: i64 = SEC * 15 / 100;
/// Frames waiting in the encoder before new ones are skipped.
const MAX_QUEUED: u64 = 30;

pub struct Params {
    pub region: RECT,
    pub system_audio: bool,
    pub mic: bool,
    pub path: PathBuf,
    pub fps: u32,
}

#[derive(Default, Debug)]
pub struct Stats {
    pub frames: u64,
    pub dropped: u64,
    pub seconds: f64,
    pub hardware: bool,
    pub warnings: Vec<String>,
}

/// Clamps a selection to one monitor and to a size H.264 encoders accept.
pub fn fit_region(r: &RECT) -> RECT {
    let m = crate::gfx::monitor_info(unsafe { MonitorFromRect(r, MONITOR_DEFAULTTONEAREST) }).0;
    fit(r, &m)
}

fn fit(r: &RECT, m: &RECT) -> RECT {
    let axis = |a: i32, b: i32, lo: i32, hi: i32| {
        let (a, b) = (a.clamp(lo, hi), b.clamp(lo, hi));
        let len = (b - a).max(128).min(hi - lo) & !1;
        let a = a.min(hi - len);
        (a, a + len)
    };
    let (left, right) = axis(r.left, r.right, m.left, m.right);
    let (top, bottom) = axis(r.top, r.bottom, m.top, m.bottom);
    RECT { left, top, right, bottom }
}

/// The slow part of starting up, which can be done before the area to record is known.
pub struct Ready {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
}

pub fn prepare() -> Result<Ready> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let (device, ctx) = create_device()?;
        Ok(Ready { device, ctx })
    }
}

/// Records until `stop` is set. `on_start` runs when the first frame has arrived.
pub fn record(ready: Ready, p: &Params, stop: &AtomicBool, on_start: impl FnOnce()) -> Result<Stats> {
    unsafe {
        let r = run(ready, p, stop, on_start);
        let _ = MFShutdown();
        if r.is_err() {
            let _ = std::fs::remove_file(&p.path);
        }
        r
    }
}

fn now() -> i64 {
    unsafe {
        let (mut c, mut f) = (0, 0);
        let _ = QueryPerformanceCounter(&mut c);
        let _ = QueryPerformanceFrequency(&mut f);
        (c as i128 * SEC as i128 / f as i128) as i64
    }
}

unsafe fn run(Ready { device, ctx }: Ready, p: &Params, stop: &AtomicBool, on_start: impl FnOnce()) -> Result<Stats> {
    let mut stats = Stats::default();
    let at = |frame: i64| frame * SEC / p.fps as i64;
    let mut cap = Capture::start(&device, &ctx, &p.region, at(1))?;

    // Open audio before the clock starts; device start-up can take a while.
    let mut audio = (p.system_audio || p.mic).then(|| Mixer::new(p.system_audio, p.mic));
    if let Some(a) = &audio {
        stats.warnings.extend(a.sources.iter().filter(|s| s.open.is_none()).map(|s| {
            if s.loopback { "system audio was unavailable" } else { "microphone was unavailable" }.to_string()
        }));
    }

    // The first frame arrives while the encoder is being opened.
    let writer = match Writer::open(p, cap.w, cap.h, audio.is_some(), Some(&device)) {
        Ok(w) => w,
        Err(_) => Writer::open(p, cap.w, cap.h, audio.is_some(), None)?,
    };
    stats.hardware = writer.hardware;

    let deadline = now() + 3 * SEC;
    while !cap.update()? {
        if now() > deadline {
            return Err(Error::new(E_FAIL, "the screen did not deliver any frames"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    on_start();
    let t0 = now();
    if let Some(a) = &mut audio {
        a.t0 = t0;
    }
    let mut n = 0i64;
    while !stop.load(Ordering::Relaxed) {
        let wait = at(n) - (now() - t0);
        if wait > 0 {
            std::thread::sleep(Duration::from_nanos(wait as u64 * 100));
        }
        cap.update()?;
        n = n.max((now() - t0) * p.fps as i64 / SEC); // skip ahead when late
        if writer.queued() > MAX_QUEUED {
            stats.dropped += 1;
        } else {
            writer.video(cap.latest.as_ref().unwrap(), at(n), at(n + 1) - at(n))?;
            stats.frames += 1;
        }
        n += 1;
        if let Some(a) = &mut audio {
            a.pump(&writer, now() - t0 - AUDIO_DELAY)?;
        }
    }
    let end = at(n);
    if let Some(a) = &mut audio {
        a.pump(&writer, end)?;
    }
    writer.sink.Finalize()?;
    stats.seconds = end as f64 / SEC as f64;
    Ok(stats)
}

unsafe fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut last = Error::from(E_FAIL);
    for (driver, flags) in [
        (D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT),
        (D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_BGRA_SUPPORT),
        (D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT),
    ] {
        let (mut d, mut c) = (None, None);
        match D3D11CreateDevice(None, driver, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d), None, Some(&mut c)) {
            Ok(()) => {
                let (d, c) = (d.unwrap(), c.unwrap());
                let _ = c.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
                return Ok((d, c));
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

// ---------------------------------------------------------------- video source

struct Capture {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    crop: D3D11_BOX,
    size: (u32, u32),
    w: u32,
    h: u32,
    latest: Option<ID3D11Texture2D>,
}

impl Capture {
    unsafe fn start(device: &ID3D11Device, ctx: &ID3D11DeviceContext, region: &RECT, frame_time: i64) -> Result<Capture> {
        let mon = MonitorFromRect(region, MONITOR_DEFAULTTONEAREST);
        let m = crate::gfx::monitor_info(mon).0;
        let item: GraphicsCaptureItem = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?.CreateForMonitor(mon)?;
        let size = item.Size()?;
        let dev: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&dev, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(true);
        let _ = session.SetIsBorderRequired(false); // Windows 11 only; Windows 10 draws a yellow border
        // On fast monitors, skip most of the frames that would not be used (newer Windows 11 only).
        let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: frame_time / 3 });
        // Some systems only deliver frames while a handler is attached.
        pool.FrameArrived(&TypedEventHandler::new(|_, _| Ok(())))?;
        session.StartCapture()?;
        let crop = D3D11_BOX {
            left: (region.left - m.left) as u32,
            top: (region.top - m.top) as u32,
            front: 0,
            right: (region.right - m.left) as u32,
            bottom: (region.bottom - m.top) as u32,
            back: 1,
        };
        Ok(Capture {
            device: device.clone(),
            ctx: ctx.clone(),
            pool,
            session,
            w: crop.right - crop.left,
            h: crop.bottom - crop.top,
            crop,
            size: (size.Width as u32, size.Height as u32),
            latest: None,
        })
    }

    /// Takes the newest frame, if any; returns whether there is an image to encode.
    unsafe fn update(&mut self) -> Result<bool> {
        let mut newest = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            if let Some(old) = newest.replace(f) {
                let _ = Direct3D11CaptureFrame::Close(&old);
            }
        }
        if let Some(f) = newest {
            let src: ID3D11Texture2D = f.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut d);
            // After a resolution change the crop may no longer fit; keep the last good picture.
            if (d.Width, d.Height) == self.size {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: self.w,
                    Height: self.h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    ..Default::default()
                };
                // The encoder may still be reading earlier textures, so every new frame gets its own.
                let mut t = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
                let t = t.unwrap();
                self.ctx.CopySubresourceRegion(&t, 0, 0, 0, 0, &src, 0, Some(&self.crop));
                self.latest = Some(t);
            }
            let _ = f.Close();
        }
        Ok(self.latest.is_some())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

// ---------------------------------------------------------------- MP4 writer

struct Writer {
    sink: IMFSinkWriter,
    video: u32,
    audio: u32,
    bytes: u32,
    hardware: bool,
}

fn pair(a: u32, b: u32) -> u64 {
    (a as u64) << 32 | b as u64
}

impl Writer {
    unsafe fn open(p: &Params, w: u32, h: u32, with_audio: bool, gpu: Option<&ID3D11Device>) -> Result<Writer> {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 4)?;
        let attrs = attrs.unwrap();
        // One thread feeds both streams, so the writer must never block; `queued` limits the backlog instead.
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        if let Some(dev) = gpu {
            let (mut token, mut mgr) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
            let mgr = mgr.unwrap();
            mgr.ResetDevice(dev, token)?;
            attrs.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &mgr)?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        }
        let sink = MFCreateSinkWriterFromURL(&HSTRING::from(p.path.as_path()), None, &attrs)?;

        let video_type = |sub: &GUID| -> Result<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, sub)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pair(w, h))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pair(p.fps, 1))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            Ok(t)
        };
        let out = video_type(&MFVideoFormat_H264)?;
        // 60 fps needs about half as much again, not double: neighbouring frames differ less.
        let bitrate = (w as u64 * h as u64 * (p.fps as u64 + 30) / 16).clamp(2_000_000, 40_000_000) as u32;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        out.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        out.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        out.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        out.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        let video = sink.AddStream(&out)?;
        let input = video_type(&MFVideoFormat_RGB32)?;
        input.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4)?;
        sink.SetInputMediaType(video, &input, None)?;

        let mut audio = 0;
        if with_audio {
            let audio_type = |sub: &GUID, bytes_per_sec: u32| -> Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, sub)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_sec)?;
                Ok(t)
            };
            audio = sink.AddStream(&audio_type(&MFAudioFormat_AAC, 24_000)?)?;
            let pcm = audio_type(&MFAudioFormat_PCM, RATE as u32 * 4)?;
            pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            sink.SetInputMediaType(audio, &pcm, None)?;
        }
        sink.BeginWriting()?;
        Ok(Writer { sink, video, audio, bytes: w * h * 4, hardware: gpu.is_some() })
    }

    unsafe fn queued(&self) -> u64 {
        let mut s = MF_SINK_WRITER_STATISTICS { cb: size_of::<MF_SINK_WRITER_STATISTICS>() as u32, ..Default::default() };
        match self.sink.GetStatistics(self.video, &mut s) {
            Ok(()) => s.qwNumSamplesReceived.saturating_sub(s.qwNumSamplesEncoded),
            Err(_) => 0,
        }
    }

    unsafe fn write(&self, stream: u32, buf: &IMFMediaBuffer, time: i64, duration: i64) -> Result<()> {
        let s = MFCreateSample()?;
        s.AddBuffer(buf)?;
        s.SetSampleTime(time)?;
        s.SetSampleDuration(duration)?;
        self.sink.WriteSample(stream, &s)
    }

    unsafe fn video(&self, t: &ID3D11Texture2D, time: i64, duration: i64) -> Result<()> {
        let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, t, 0, false)?;
        buf.SetCurrentLength(self.bytes)?;
        self.write(self.video, &buf, time, duration)
    }

    unsafe fn audio(&self, pcm: &[i16], first_frame: i64) -> Result<()> {
        let len = size_of_val(pcm) as u32;
        let buf = MFCreateMemoryBuffer(len)?;
        let mut p = std::ptr::null_mut();
        buf.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, p, len as usize);
        buf.Unlock()?;
        buf.SetCurrentLength(len)?;
        let at = |f: i64| f * SEC / RATE;
        let end = first_frame + pcm.len() as i64 / 2;
        self.write(self.audio, &buf, at(first_frame), at(end) - at(first_frame))
    }
}

// ---------------------------------------------------------------- audio

/// Samples of one device, positioned on the recording's timeline.
#[derive(Default)]
struct Track {
    fifo: VecDeque<[f32; 2]>,
    base: i64, // timeline frame of fifo[0]
}

impl Track {
    /// Adds samples captured at timeline frame `pos`. Small timing jitter is ignored so that continuous
    /// sound stays continuous; real gaps become silence.
    fn push(&mut self, pos: i64, samples: impl ExactSizeIterator<Item = [f32; 2]>) {
        const JITTER: i64 = RATE / 25; // 40 ms
        let diff = pos - (self.base + self.fifo.len() as i64);
        let mut skip = 0;
        if diff > JITTER || (diff > 0 && self.fifo.is_empty()) {
            self.fifo.extend(std::iter::repeat_n([0.0; 2], diff as usize));
        } else if diff < -JITTER || (diff < 0 && self.fifo.is_empty()) {
            skip = (-diff) as usize;
        }
        self.fifo.extend(samples.skip(skip));
    }

    /// Adds `out.len()` frames from the front to `out`; missing ones count as silence.
    fn mix(&mut self, out: &mut [[f32; 2]]) {
        let n = out.len().min(self.fifo.len());
        for (o, s) in out.iter_mut().zip(self.fifo.drain(..n)) {
            o[0] += s[0];
            o[1] += s[1];
        }
        self.base += out.len() as i64;
    }
}

struct Source {
    loopback: bool,
    open: Option<(IAudioClient, IAudioCaptureClient)>,
    retry_at: i64,
    track: Track,
}

impl Source {
    unsafe fn connect(loopback: bool) -> Result<(IAudioClient, IAudioCaptureClient)> {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(if loopback { eRender } else { eCapture }, eConsole)?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let fmt = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: 2,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if loopback {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, SEC, 0, &fmt, None)?;
        let cap = client.GetService()?;
        client.Start()?;
        Ok((client, cap))
    }

    unsafe fn drain(&mut self, t0: i64) -> Result<()> {
        let Some((_, cap)) = &self.open else { return Ok(()) };
        while cap.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags, mut qpc) = (std::ptr::null_mut(), 0, 0, 0u64);
            cap.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))?;
            let end = self.track.base + self.track.fifo.len() as i64;
            let pos = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 { end } else { (qpc as i64 - t0) * RATE / SEC };
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                self.track.push(pos, vec![[0.0; 2]; frames as usize].into_iter());
            } else {
                self.track.push(pos, std::slice::from_raw_parts(data as *const [f32; 2], frames as usize).iter().copied());
            }
            cap.ReleaseBuffer(frames)?;
        }
        Ok(())
    }
}

struct Mixer {
    sources: Vec<Source>,
    t0: i64,
    written: i64,
}

impl Mixer {
    unsafe fn new(system: bool, mic: bool) -> Mixer {
        let sources = [(system, true), (mic, false)]
            .into_iter()
            .filter(|(on, _)| *on)
            .map(|(_, loopback)| Source { loopback, open: Source::connect(loopback).ok(), retry_at: 0, track: Track::default() })
            .collect();
        Mixer { sources, t0: 0, written: 0 }
    }

    /// Collects captured sound and writes the mix up to `until` (100 ns since the start).
    unsafe fn pump(&mut self, w: &Writer, until: i64) -> Result<()> {
        for s in &mut self.sources {
            // The default device can vanish mid-recording (headphones unplugged): reopen it once a second.
            if s.open.is_none() && now() >= s.retry_at {
                s.open = Source::connect(s.loopback).ok();
                s.retry_at = now() + SEC;
            }
            if s.drain(self.t0).is_err() {
                s.open = None;
                s.retry_at = now() + SEC / 2;
            }
        }
        let n = until * RATE / SEC - self.written;
        if n <= 0 {
            return Ok(());
        }
        let mut mix = vec![[0f32; 2]; n as usize];
        for s in &mut self.sources {
            s.track.mix(&mut mix);
        }
        let pcm: Vec<i16> = mix.iter().flatten().map(|v| (v.clamp(-1.0, 1.0) * 32767.0) as i16).collect();
        w.audio(&pcm, self.written)?;
        self.written += n;
        Ok(())
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        for (client, _) in self.sources.iter().filter_map(|s| s.open.as_ref()) {
            unsafe {
                let _ = client.Stop();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn region_is_even_inside_monitor_and_not_tiny() {
        let m = r(0, 0, 1920, 1080);
        assert_eq!(fit(&r(10, 10, 411, 311), &m), r(10, 10, 410, 310));
        assert_eq!(fit(&r(1900, 1070, 1920, 1080), &m), r(1792, 952, 1920, 1080));
        assert_eq!(fit(&r(-50, -50, 3000, 2000), &m), m);
        // Monitor left of the primary one.
        assert_eq!(fit(&r(-1920, 0, 100, 500), &r(-1920, 0, 0, 1080)), r(-1920, 0, 0, 500));
    }

    fn ones(n: usize) -> impl ExactSizeIterator<Item = [f32; 2]> {
        vec![[1.0; 2]; n].into_iter()
    }

    #[test]
    fn track_places_sound_on_the_timeline() {
        let mut t = Track::default();
        t.push(-100, ones(300)); // started 100 frames before the recording
        assert_eq!(t.fifo.len(), 200);
        t.push(210, ones(100)); // jitter: stays continuous
        assert_eq!(t.fifo.len(), 300);
        t.push(10_300, ones(10)); // a real gap becomes silence
        assert_eq!(t.fifo.len(), 10_310);
        assert_eq!(t.fifo[5_000], [0.0; 2]);

        let mut out = vec![[0.0; 2]; 20_000];
        t.mix(&mut out);
        assert_eq!((out[299], out[300], out[10_305], out[10_310]), ([1.0; 2], [0.0; 2], [1.0; 2], [0.0; 2]));
        assert_eq!((t.base, t.fifo.len()), (20_000, 0));
        t.push(19_990, ones(20)); // partly too late
        assert_eq!(t.fifo.len(), 10);
    }
}
