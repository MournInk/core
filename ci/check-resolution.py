"""Keep version parsing and resolution independent of host services."""

from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "crates/mcl-core/src"
FORBIDDEN = re.compile(
    r"\b(?:tokio|reqwest|hyper|async_std|futures_util|tempfile|std::(?:fs|env|net|process|thread))\b"
    r"|\b(?:crate|super)::(?:auth|net|install|java|launch|launcher|modloader|progress|storage|util)\b"
    r"|\b(?:Platform::current|async\s+fn)\b|\.await\b"
    r"|\.(?:exists|try_exists|is_file|is_dir|metadata|symlink_metadata|canonicalize|read_dir|ensure_skeleton)\s*\("
)


def check_source(path):
    code = path.read_text(encoding="utf-8")
    # Include feature-gated modules even when the minimal build excludes them.
    code = re.sub(r"^\s*//.*$", "", code, flags=re.MULTILINE)
    code = re.sub(r"\s*::\s*", "::", code)
    for prefix, imports in re.findall(r"\b(std|crate|super)::\{([^{}]+)\}", code):
        code += "\n" + "\n".join(prefix + "::" + item.strip() for item in imports.split(","))
    match = FORBIDDEN.search(code)
    if match:
        raise SystemExit(f"{path.relative_to(ROOT)} depends on {match[0]}")


def check():
    files = sorted(path for module in ["version", "resolve"]
                   for path in (SOURCE / module).rglob("*.rs"))
    if not all(SOURCE / module / "mod.rs" in files for module in ["version", "resolve"]):
        raise SystemExit("Missing resolution sources")
    for path in files:
        check_source(path)
    tree = subprocess.check_output(
        ["cargo", "tree", "--locked", "-p", "mcl-core", "--no-default-features",
         "--edges", "normal", "--prefix", "none", "--target", "all"], cwd=ROOT, text=True)
    dependencies = {line.split()[0] for line in tree.splitlines() if line.strip()}
    forbidden = dependencies.intersection({"tokio", "reqwest", "hyper", "async-std", "mio",
                                           "futures-util", "native-tls", "rustls", "zip", "sha1"})
    if forbidden:
        raise SystemExit(f"Unexpected minimal dependencies: {sorted(forbidden)}")
    print(f"Checked {len(files)} source files and {len(dependencies)} packages across targets")


if __name__ == "__main__":
    check()
