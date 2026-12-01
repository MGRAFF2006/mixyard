use std::process::ExitCode;
fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--help"] || args == ["-h"] {
        println!("Usage: mixyard-runtime serve|inventory [--instance NAME]\n       mixyard-runtime serve [--instance NAME] [--inventory-fixture-helper /ABSOLUTE/HELPER] [--worker /ABSOLUTE/mixyard-pw-worker] [--store PROFILE-STORE-DIR]\nRead-only PipeWire/installed Windows/CoreAudio discovery; fixture helpers always produce simulated evidence. Linux preview: audio starts only with an explicit audio-apply; Windows/macOS have no audio backend. No automatic startup.");
        return ExitCode::SUCCESS;
    }
    let mut instance = "default";
    let mut instance_seen = false;
    let mut fixture_helper = None;
    #[allow(unused_mut)]
    let mut audio = mixyard::runtime::AudioOptions::default();
    #[cfg(target_os = "linux")]
    let (mut worker_seen, mut store_seen) = (false, false);
    let command = args.first().map(String::as_str).unwrap_or("");
    if !matches!(command, "serve" | "inventory") {
        return ExitCode::from(2);
    }
    let (flags, remainder) = args[1..].as_chunks::<2>();
    for flag in flags {
        match flag[0].as_str() {
            "--instance" if !instance_seen => {
                instance = &flag[1];
                instance_seen = true;
            }
            "--inventory-fixture-helper"
                if command == "serve"
                    && fixture_helper.is_none()
                    && std::path::Path::new(&flag[1]).is_absolute() =>
            {
                fixture_helper = Some(std::path::PathBuf::from(&flag[1]))
            }
            #[cfg(target_os = "linux")]
            "--worker"
                if command == "serve"
                    && !worker_seen
                    && std::path::Path::new(&flag[1]).is_absolute() =>
            {
                worker_seen = true;
                audio.worker = Some(std::path::PathBuf::from(&flag[1]));
            }
            #[cfg(target_os = "linux")]
            "--store" if command == "serve" && !store_seen && !flag[1].is_empty() => {
                store_seen = true;
                audio.store = Some(std::path::PathBuf::from(&flag[1]));
            }
            _ => return ExitCode::from(2),
        }
    }
    if !remainder.is_empty() {
        return ExitCode::from(2);
    }
    let result = if command == "inventory" {
        mixyard::runtime::client(instance, "inventory", &mut std::io::stdout().lock())
    } else {
        mixyard::runtime::serve_with(
            instance,
            mixyard::runtime::inventory::Options { fixture_helper },
            audio,
        )
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!(
                "{}",
                serde_json::json!({"ipcVersion":1,"requestId":null,"error":{"code":"runtime-io-error","message":e.to_string()}})
            );
            ExitCode::from(4)
        }
    }
}
