import os, subprocess

roots = ["crates", "app/src", "app/src-tauri/src", "app/index.html", "app/style.css",
         "app/src/style.css", "app/package.json", "app/src-tauri/Cargo.toml",
         "app/src-tauri/tauri.conf.json", "deploy", "docs", "Cargo.toml"]
exts = (".rs", ".ts", ".html", ".css", ".toml", ".json", ".yml", ".md", ".sh", ".conf")
rows = []
for root in roots:
    if os.path.isfile(root):
        paths = [root]
    elif os.path.isdir(root):
        paths = []
        for d, dirs, files in os.walk(root):
            dirs[:] = [x for x in dirs if x not in ("node_modules", "target", ".git", "gen", "icons", ".miwork-bak")]
            for f in files:
                if f.endswith(exts) and ".miwork-bak" not in d:
                    paths.append(os.path.join(d, f))
    else:
        continue
    for p in sorted(set(paths)):
        try:
            n = sum(1 for _ in open(p, encoding="utf-8", errors="replace"))
        except Exception:
            n = 0
        rows.append((p, n))
rows.sort(key=lambda r: (-r[1]))
total = sum(r[1] for r in rows)
print("files", len(rows), "lines", total)
for p, n in rows:
    print(f"{n:6d}  {p}")
