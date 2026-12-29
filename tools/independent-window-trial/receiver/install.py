"""Wire the deterministic control peer into a disposable Tauri test checkout."""
import argparse
from pathlib import Path
import shutil

HERE = Path(__file__).resolve().parent


def segment(source, first, last, replacement):
    if source.count(first) != 1 or source.count(last) != 1:
        raise ValueError(f"Test harness needs updating at {first!r} or {last!r}")
    a = source.index(first)
    b = source.index(last, a + len(first))
    return source[:a] + replacement + source[b:]


def once(text, needle, replacement):
    if text.count(needle) != 1:
        raise ValueError(f"Unexpected trial hook: {needle}")
    return text.replace(needle, replacement)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path.cwd())
    args = parser.parse_args()
    ui = args.root / "apps/oink/src-tauri/src"
    trial = ui / "trial.rs"
    if trial.exists():
        raise SystemExit("Use a fresh test checkout")
    app = (ui / "app.rs").read_text(encoding="utf-8")
    viewer = (ui / "viewer.rs").read_text(encoding="utf-8")
    native = (ui / "native_viewer.rs").read_text(encoding="utf-8")
    lib = (ui / "lib.rs").read_text(encoding="utf-8")
    # Keep the same command handler, application state, window events and shutdown.
    # There is no production agent, service registration, input hook or tray here.
    app = segment(app, "    let ui_lock;", "    let boot = BootInfo::new(remote_api.is_some());", """    let ui_lock = None;
    let remote_api = None::<RemoteApi>;
    let api = None::<Arc<dyn AgentApi>>;
""")
    app = segment(app, "        .setup(|app| {", "        .build(tauri::generate_context!())", """        .setup(|app| {
            crate::app_icon::initialize(app.handle());
            crate::trial::start(app.handle());
            Ok(())
        })
""")
    viewer = segment(viewer, "fn api(app: &AppHandle)", "pub(crate) fn registered(", """fn api(app: &AppHandle) -> Result<Arc<crate::trial::Api>, ApiError> {
    Ok(app.state::<Arc<crate::trial::Api>>().inner().clone())
}

""")
    marker = "        let (gaps, p95, long_gaps) = cadence::summarize(intervals);"
    if native.count(marker) != 1:
        raise ValueError("Unexpected native statistics layout")
    native = native.replace(marker, marker + """
        crate::trial::sample(&shared.label, crate::trial::Rate {
            presented: stats.presented,
            decoded: stats.decoded,
            dropped: stats.dropped,
            scaled: stats.scaled,
            intervals_over_33ms: long_gaps as u64,
            worst_interval_p95_ms: p95,
            ..Default::default()
        });""")
    received = "let received = b.assembly.frames.saturating_sub(a.assembly.frames);"
    native = once(native, received, received + """
        crate::trial::highreso::observe(&shared.label, current.0, seconds, received, &stats, p95, gaps);""")
    shell = (ui / "shell.rs").read_text(encoding="utf-8")
    shell = once(shell, "crate::viewer::creation_failed(&handle, &label);",
                 'crate::trial::failure("create_webview",error); crate::viewer::creation_failed(&handle, &label);')
    shell = once(shell, 'fn create_viewer(app: &AppHandle, label: &str) -> tauri::Result<()> {',
                 'fn create_viewer(app: &AppHandle, label: &str) -> tauri::Result<()> { crate::trial::mark("create_viewer");')
    attach = ') -> Result<Attached, ApiError> {'
    viewer = once(viewer, attach, attach + ' crate::trial::mark("ipc_attach");')
    viewer = once(viewer, 'let mut native = attach_native(&app, &window).await;',
                  'crate::trial::mark("native_attach"); let mut native = attach_native(&app, &window).await;')
    viewer = once(viewer, 'let (created, picture) = tokio::sync::oneshot::channel();',
                  'crate::trial::mark("create_picture"); let (created, picture) = tokio::sync::oneshot::channel();')
    viewer = once(viewer, '(Err(error), entry) => {',
                  '(Err(error), entry) => { crate::trial::failure("native_start",&format!("{error:#}"));')
    viewer = once(viewer, 'if let Err(error) = delivered {',
                  'if let Err(error) = delivered { crate::trial::failure("deliver_answer",&format!("{error:#}"));')
    native = once(native, 'let events = Arc::clone(&shared);',
                  'crate::trial::mark("presenter_start"); let events = Arc::clone(&shared);')
    native = once(native, 'Event::Failed(error) => {',
                  'Event::Failed(error) => { crate::trial::failure("decoder_runtime",&error);')
    native = once(native, 'Ok(presenter) => Arc::new(presenter),',
                  'Ok(presenter) => {crate::trial::route(label, presenter.software()); crate::trial::mark("presenter_ready"); Arc::new(presenter)},')
    native = once(native, 'return Err(error.context("this machine cannot present natively"));',
                  'crate::trial::failure("presenter_start",&format!("{error:#}")); return Err(error.context("this machine cannot present natively"));')
    native = once(native, 'let (track, answer) = group.attach(slot, &shared, offer, on_frame).await?;',
                  'crate::trial::mark("answer_start"); let (track, answer) = group.attach(slot, &shared, offer, on_frame).await.inspect_err(|e| crate::trial::failure("answer_create",&format!("{e:#}")))?; crate::trial::mark("answer_ready");')
    presenter = args.root / "crates/oink-present/src/windows/mod.rs"
    pipeline = presenter.read_text(encoding="utf-8")
    for expr, phase in [('Gpu::new()', 'gpu'), ('Decoder::<Meta>::new(&gpu.manager, None)', 'decoder'),
                        ('Output::new(&gpu, window.handle(), size)', 'output')]:
        pipeline = once(pipeline, expr + '?', expr + '.map_err(|e| e.context("qa-' + phase + '"))?')
    pipeline = pipeline.replace("software::Bitmap::from_sample(sample, *layout, picture.meta.size, size)?",
                                'software::Bitmap::from_sample(sample, *layout, picture.meta.size, size).context("qa-bitmap")?')
    pipeline = pipeline.replace('window.publish(software::Bitmap::from_sample(sample, *layout, picture.meta.size, size).context("qa-bitmap")?)',
                                'window.publish(software::Bitmap::from_sample(sample, *layout, picture.meta.size, size).context("qa-bitmap")?).context("qa-publish")')
    presenter.write_text(pipeline, encoding="utf-8")
    # Keep diagnostics confined to this disposable checkout. Only numeric
    # totals leave the paint callback; the screen probe verifies each colour.
    present_lib = presenter.parent.parent / "lib.rs"
    with present_lib.open("a", encoding="utf-8") as lib_file:
        lib_file.write("\n#[cfg(windows)] mod trial_pixels { use crate::nv12;\n")
        lib_file.write((HERE / "stripe.rs").read_text(encoding="utf-8"))
        lib_file.write("\n}\n#[cfg(windows)] pub use trial_pixels::{TRIAL_PAINT,TRIAL_STRIPES,trial_nv12,trial_painted};\n")
        for key in ("TRIAL_BLITS", "TRIAL_EMPTY_BLITS", "TRIAL_LIT", "TRIAL_DC_LIT"):
            lib_file.write(f"\n#[cfg(windows)] pub static {key}: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);\n")
    decoder = presenter.parent / "decoder.rs"
    decode = decoder.read_text(encoding="utf-8")
    for expr, phase in [
        ("attributes.SetUINT32(&CODECAPI_AVDecVideoAcceleration_H264, u32::from(manager.is_some()))", "acceleration"),
        ("attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1)", "latency"),
        ("transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)", "begin"),
        ("transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)", "start"),
        ("sample.GetSampleTime()", "timestamp"),
        ("layout.sample()", "sample"),
    ]:
        decode = decode.replace(expr + "?", expr + '.context("qa-mf-' + phase + '")?')
    decoder.write_text(decode, encoding="utf-8")
    software = presenter.parent / "software.rs"
    paint = software.read_text(encoding="utf-8")
    paint = paint.replace('sample.ConvertToContiguousBuffer()?', 'sample.ConvertToContiguousBuffer().context("qa-nv12-buffer")?')
    paint = paint.replace('buffer.Lock(&mut data, None, Some(&mut length))?', 'buffer.Lock(&mut data, None, Some(&mut length)).context("qa-nv12-lock")?')
    planes = 'let (y, uv) = nv12.split_at(stride * rows);'
    paint = once(paint, planes, planes + ' crate::trial_nv12(y,uv,stride,w,h);')
    paint = once(paint, '            StretchDIBits(', '            let rows_painted = StretchDIBits(')
    end = '                SRCCOPY,\n            );'
    paint = once(paint, end, end + """
            if crate::TRIAL_BLITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 31 == 0 {
                let pixel = self.pixels[h as usize / 2 * w as usize + w as usize / 2];
                let lit = |c: u32| (0..3).any(|i| (c >> (i * 8)) & 255u32 > 100);
                if lit(pixel) {
                    crate::TRIAL_LIT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                let actual = windows::Win32::Graphics::Gdi::GetPixel(dc, client.0 as i32 / 2, client.1 as i32 / 2).0;
                if actual != u32::MAX && lit(actual) {
                    crate::TRIAL_DC_LIT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            if rows_painted == 0 || rows_painted == -1 {
                crate::TRIAL_EMPTY_BLITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else {
                crate::trial_painted(&self.pixels, w as usize, h as usize);
            }""")
    software.write_text(paint, encoding="utf-8")
    for name, text in [
        ("shell.rs", shell),
        ("app.rs", app), ("viewer.rs", viewer), ("native_viewer.rs", native),
        ("lib.rs", lib + '\n#[cfg(any(target_os = "macos", windows))]\nmod trial;\n')
    ]:
        (ui / name).write_text(text, encoding="utf-8")
    for name in ["trial.rs", *[f"card-{index}.h264" for index in range(4)]]:
        shutil.copyfile(HERE / name, ui / name)


if __name__ == "__main__":
    main()
