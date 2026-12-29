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
    for name, text in [
        ("app.rs", app), ("viewer.rs", viewer), ("native_viewer.rs", native),
        ("lib.rs", lib + '\n#[cfg(any(target_os = "macos", windows))]\nmod trial;\n')
    ]:
        (ui / name).write_text(text, encoding="utf-8")
    for name in ["trial.rs", *[f"card-{index}.h264" for index in range(4)]]:
        shutil.copyfile(HERE / name, ui / name)


if __name__ == "__main__":
    main()
