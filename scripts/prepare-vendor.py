#!/usr/bin/env python3
"""Generate vendor/pluto-engine from the Pluto checkout.

Copies the crate manifest (workspace deps resolved to explicit
pins/paths) and symlinks every src file except
renderer_process.rs, which is replaced by the Android stub in
vendor-stub/. The Pluto checkout is only read, never written.
Re-run after pulling Pluto. PLUTO_DIR overrides the checkout
location (default: ../infektedpc/pluto next to this project).
"""
import os, re, shutil, sys

root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
pluto = os.environ.get("PLUTO_DIR") or os.path.join(
    os.path.dirname(root), "infektedpc", "pluto")
engine = os.path.join(pluto, "crates", "pluto-engine")
if not os.path.isdir(engine):
    sys.exit(f"Pluto engine crate not found at {engine} (set PLUTO_DIR)")

# Workspace pins from Pluto's root Cargo.toml (2026-12-17).
pins = {
    "tokio": '{ version = "1", features = ["full"] }',
    "tokio-util": '"0.7"', "tracing": '"0.1"',
    "serde": '{ version = "1", features = ["derive"] }',
    "serde_json": '"1"', "slotmap": '"1"',
    "tokio-tungstenite": '{ version = "0.26.2", features = ["rustls-tls-webpki-roots"] }',
    "futures-util": '{ version = "0.3", default-features = false, features = ["sink", "std"] }',
    "libc": '"0.2"', "http": '"1"', "rayon": '"1"', "url": '"2"',
}
def dep_line(name):
    if name.startswith("pluto-"):
        return f'{name} = {{ path = "../../../infektedpc/pluto/crates/{name}", version = "0.10.46" }}'
    return f"{name} = {pins[name]}"

src_toml = open(os.path.join(engine, "Cargo.toml")).read()
out, section = [], None
for line in src_toml.splitlines():
    m = re.match(r"\[([\w-]+)\]", line)
    if m:
        section = m.group(1)
        if section == "dev-dependencies":
            break  # tests are not built from the vendor copy
    if line.startswith("version.workspace"):
        line = 'version = "0.10.46"'
    elif line.startswith("edition.workspace"):
        line = 'edition = "2024"'
    elif line.startswith("license.workspace"):
        line = 'license = "MIT OR Apache-2.0"'
    else:
        m = re.match(r"([\w-]+)\.workspace = true", line)
        if m:
            line = dep_line(m.group(1))
    out.append(line)
out.append("")
out.append("[workspace]  # detach from any parent workspace")

vendor = os.path.join(root, "vendor", "pluto-engine")
shutil.rmtree(vendor, ignore_errors=True)
os.makedirs(os.path.join(vendor, "src"))
open(os.path.join(vendor, "Cargo.toml"), "w").write("\n".join(out) + "\n")
for name in os.listdir(os.path.join(engine, "src")):
    dst = os.path.join(vendor, "src", name)
    if name == "renderer_process.rs":
        shutil.copy(os.path.join(root, "vendor-stub",
                                 "renderer_process_android.rs"), dst)
    else:
        os.symlink(os.path.join(engine, "src", name), dst)
print(f"vendor/pluto-engine generated from {engine}")
