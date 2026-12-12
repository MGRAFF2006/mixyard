use std::fs;
use std::path::Path;
use std::process::Command;

// Mixyard: the web UI is part of the daemon binary, so a failed npm step must fail the build
// with npm's own output instead of surfacing later as a missing `dist/` directory.
fn run(program: &str, args: &[&str], dir: &str) {
    let what = format!("`{program} {}` in {dir}", args.join(" "));
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("could not start {what}: {e}. Node.js and npm are required."));
    if !output.status.success() {
        panic!(
            "{what} failed ({})\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn main() {
    // Only the UI sources: watching all of ../web would include node_modules/ and dist/, which
    // this script writes, and rebuild the UI on every build.
    for input in [
        "../web/src",
        "../web/public",
        "../web/index.html",
        "../web/package.json",
        "../web/package-lock.json",
        "../web/vite.config.js",
    ] {
        println!("cargo:rerun-if-changed={input}");
    }

    // Grab the current git revision of the project (useful for logging)
    let version = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .unwrap_or_else(|| "Unknown".to_string());

    println!("cargo:rustc-env=GIT_HASH={}", version);

    println!("Building Web Interface..");

    // `npm ci` installs exactly what package-lock.json records, like `cargo --locked`.
    run("npm", &["ci", "--no-audit", "--no-fund"], "../web");
    run("npm", &["run", "build"], "../web");

    // Delete anything that exists already, and move the content in
    let content = Path::new("./web-content");
    if content.exists() {
        fs::remove_dir_all(content).expect("Error Deleting Directory!");
    }
    fs::rename("../web/dist/", content).expect("Unable to install UI");
}
