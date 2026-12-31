#!/usr/bin/env python3
"""Build a committed native QA app without modifying the source checkout.

Python 3.12+, Git, npm, and the installed Rust toolchain are required.
Example (from any clean worktree):
  python3 src-tauri/src/editor/qa_bootstrap.py \
    --evidence-root /absolute/path/to/evidence --revision HEAD

The app embeds the production frontend: it needs neither Vite nor localhost:1420.
manifest.json records the exact commit, app path, profile and launch command.
Add --launch to supervise a native session, with PID-specific cleanup on exit.
"""

import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import signal
import subprocess
import sys
import tarfile
import time
import tomllib


def run(command, cwd, env, log, timeout=900):
    print("RUN " + " ".join(map(str, command)), flush=True)
    with log.open("w") as output:
        process = subprocess.Popen(
            command, cwd=cwd, env=env, stdout=output,
            stderr=subprocess.STDOUT, start_new_session=os.name != "nt",
        )
        try:
            code = process.wait(timeout=timeout)
        finally:
            if os.name != "nt":
                try:
                    os.killpg(process.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            elif process.poll() is None:
                process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                if os.name != "nt":
                    os.killpg(process.pid, signal.SIGKILL)
                else:
                    process.kill()
                process.wait(timeout=10)
    if code:
        raise RuntimeError(f"exit {code}: {command}; see {log}")


def git(repo, *args):
    return subprocess.check_output(
        ["git", "-C", str(repo), *args], text=True, timeout=30,
    ).strip()


def seed_registry(source_home, destination_home, lock_path):
    """Copy public dependency caches; never symlink writable build caches."""
    registry = source_home / "registry"
    if not registry.is_dir():
        return
    index = registry / "index"
    if index.is_dir():
        shutil.copytree(index, destination_home / "registry/index", dirs_exist_ok=True)
    packages = tomllib.loads(lock_path.read_text())["package"]
    for package in packages:
        if not package.get("source", "").startswith("registry+"):
            continue
        name = f"{package['name']}-{package['version']}.crate"
        for archive in (registry / "cache").glob("*/" + name):
            target = destination_home / "registry/cache" / archive.parent.name / name
            target.parent.mkdir(parents=True, exist_ok=True)
            if not target.exists():
                shutil.copy2(archive, target)


def native_pids(executable):
    listing = subprocess.check_output(["ps", "-axo", "pid=,command="], text=True, timeout=10)
    return {
        int(parts[0]) for line in listing.splitlines()
        if len(parts := line.strip().split(None, 1)) == 2 and parts[1] == str(executable)
    }


def stop_pid(pid):
    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        pass


def launch(manifest, seconds, env):
    executable = Path(manifest["executable"])
    profile = Path(manifest["profile_dir"])
    profile.mkdir(parents=True, exist_ok=True)
    env = {**env, "BUZZERCUT_PROFILE_DIR": str(profile)}
    logs = Path(manifest["run_dir"])
    child = None
    owned = set()
    try:
        if platform.system() == "Darwin":
            before = native_pids(executable)
            child = subprocess.Popen([
                "open", "-n", "-W", "--env", "BUZZERCUT_PROFILE_DIR=" + str(profile),
                "--stdout", str(logs / "native-stdout.log"),
                "--stderr", str(logs / "native-stderr.log"), manifest["app_path"],
            ], env=env)
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                owned.update(native_pids(executable) - before)
                if owned:
                    break
                if child.poll() is not None:
                    raise RuntimeError(f"native launch exited {child.returncode}")
                time.sleep(0.1)
            if not owned:
                raise RuntimeError("native process was not observed within 15 seconds")
        else:
            with (logs / "native-stdout.log").open("w") as stdout, (logs / "native-stderr.log").open("w") as stderr:
                child = subprocess.Popen([str(executable)], env=env, stdout=stdout, stderr=stderr)
            owned.add(child.pid)
        (logs / "native-session.json").write_text(json.dumps({
            "pids": sorted(owned), "profile_dir": str(profile), "revision": manifest["revision"],
        }, indent=2))
        print("NATIVE_READY " + json.dumps({"pids": sorted(owned), "app_path": manifest["app_path"]}), flush=True)
        try:
            code = child.wait(timeout=seconds)
            if code:
                raise RuntimeError(f"native session exited {code}")
        except subprocess.TimeoutExpired:
            print("Native check time limit reached; stopping owned session", flush=True)
    finally:
        for pid in owned:
            stop_pid(pid)
        if child is not None:
            if child.poll() is None:
                child.terminate()
            try:
                child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--evidence-root", type=Path)
    parser.add_argument("--manifest", type=Path, help="reuse an already-built artifact; needs no Git checkout")
    parser.add_argument("--revision", default="HEAD", help="exact Git commit to build; defaults to this checkout's HEAD")
    parser.add_argument("--launch", action="store_true", help="launch and supervise the built native app")
    parser.add_argument("--run-seconds", type=int, default=900, help="maximum native session duration")
    args = parser.parse_args()
    if args.run_seconds < 1:
        parser.error("--run-seconds must be positive")
    if args.manifest:
        manifest = json.loads(args.manifest.read_text())
        if not Path(manifest["executable"]).is_file():
            raise RuntimeError("manifest executable is missing; run the build bootstrap first")
        print(json.dumps(manifest, indent=2), flush=True)
        if args.launch:
            launch(manifest, args.run_seconds, os.environ.copy())
        return
    if not args.evidence_root or not args.evidence_root.is_absolute():
        parser.error("--evidence-root must be absolute")
    repo = Path(git(Path(__file__).resolve().parent, "rev-parse", "--show-toplevel"))
    evidence = args.evidence_root.resolve()
    if evidence.is_relative_to(repo):
        parser.error("Evidence must be outside this source checkout")
    revision = git(repo, "rev-parse", "--verify", args.revision + "^{commit}")
    run_dir = evidence / ("native-qa-" + revision)
    run_dir.mkdir(parents=True, exist_ok=True)
    manifest_path = run_dir / "manifest.json"
    env = os.environ.copy()
    env.pop("TAURI_CONFIG", None)
    if manifest_path.exists():
        manifest = json.loads(manifest_path.read_text())
        if manifest["revision"] != revision or not Path(manifest["executable"]).is_file():
            raise RuntimeError("existing QA manifest is incomplete; use a fresh evidence root")
    else:
        source = run_dir / "source"
        if source.exists():
            raise RuntimeError("incomplete build exists; use a fresh evidence root (partial outputs were preserved)")
        archive = run_dir / "source.tar"
        with archive.open("wb") as output:
            subprocess.run(["git", "-C", str(repo), "archive", revision], stdout=output, check=True, timeout=60)
        source.mkdir()
        with tarfile.open(archive) as snapshot:
            snapshot.extractall(source, filter="data")
        cache = evidence / "native-qa-cache"
        cargo_home = cache / "cargo"
        seed_registry(Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))), cargo_home, source / "src-tauri/Cargo.lock")
        temp_dir = run_dir / "tmp"
        temp_dir.mkdir(exist_ok=True)
        env.update({
            "CARGO_HOME": str(cargo_home), "CARGO_TARGET_DIR": str(run_dir / "target"),
            "npm_config_cache": str(cache / "npm"), "TMPDIR": str(temp_dir),
            "XDG_CACHE_HOME": str(cache / "xdg"),
        })
        if shutil.which("rustup"):
            # Direct installed tools avoid rustup writing outside Evidence during builds.
            for variable, tool in [("CARGO", "cargo"), ("RUSTC", "rustc"), ("RUSTDOC", "rustdoc")]:
                env[variable] = subprocess.check_output(["rustup", "which", tool], text=True, timeout=30).strip()
            env["PATH"] = str(Path(env["CARGO"]).parent) + os.pathsep + env["PATH"]
        run(["npm", "ci", "--no-audit", "--no-fund"], source, env, run_dir / "npm-ci.log")
        run(["bash", "setup-ffmpeg.sh"], source, env, run_dir / "ffmpeg-setup.log")
        name = "BuzzerCut QA " + revision[:12]
        config = run_dir / "tauri-qa.json"
        config.write_text(json.dumps({"productName": name, "identifier": "me.buzzercut.qa.r" + revision[:12]}))
        bundle_args = ["--bundles", "app"] if platform.system() == "Darwin" else ["--no-bundle"]
        command = ["npm", "run", "tauri", "--", "build", "--debug", *bundle_args, "--config", str(config)]
        run(command, source, env, run_dir / "native-build.log")
        if platform.system() == "Darwin":
            app = run_dir / "target/debug/bundle/macos" / (name + ".app")
            executable = app / "Contents/MacOS/buzzercut"
        else:
            executable = run_dir / "target/debug" / ("buzzercut.exe" if os.name == "nt" else "buzzercut")
            app = executable
        if not executable.is_file() or not (source / "dist/index.html").is_file():
            raise RuntimeError("build did not produce the native executable and embedded frontend")
        manifest = {
            "revision": revision, "run_dir": str(run_dir), "source_dir": str(source),
            "app_path": str(app), "executable": str(executable),
            "profile_dir": str(run_dir / "profile"), "frontend": "embedded; no Vite server required",
            "build_command": command,
            "launch_command": [sys.executable, str(source / "src-tauri/src/editor/qa_bootstrap.py"), "--manifest", str(manifest_path), "--launch"],
        }
        manifest_path.write_text(json.dumps(manifest, indent=2))
    print("QA_MANIFEST " + str(manifest_path), flush=True)
    print(json.dumps(manifest, indent=2), flush=True)
    if args.launch:
        launch(manifest, args.run_seconds, env)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        main()
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"QA bootstrap failed: {error}", file=sys.stderr)
        sys.exit(1)
