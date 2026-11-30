#!/usr/bin/env python3
"""Check report links, schema, fixed sample hashes and optional disassembly.

No application module is executed; SQLite databases exist only in memory.
Use --dumps with a directory of dump.py output named by slash -> '__'.
"""

import argparse
import hashlib
import json
from pathlib import Path
import re
import sqlite3
from urllib.parse import unquote

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]


def schema(sql):
    db = sqlite3.connect(":memory:")
    db.executescript(sql)
    tables = [r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")]
    result = {}
    for table in sorted(tables):
        result[table] = list(db.execute(f'PRAGMA table_info("{table}")'))
    indexes = list(db.execute("SELECT name,tbl_name,sql FROM sqlite_master WHERE type='index' AND sql IS NOT NULL ORDER BY name"))
    db.close()
    return result, [(n, t, re.sub(r"\s+", " ", s).strip()) for n, t, s in indexes]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sample", type=Path, default=REPO / "SourceCode/astro/releases/v1.9.16/extracted")
    parser.add_argument("--dumps", type=Path)
    args = parser.parse_args()
    failures = []
    links = 0
    for doc in HERE.glob("*.md"):
        for target in re.findall(r"\]\(([^)]+)\)", doc.read_text()):
            target = unquote(target.split("#", 1)[0])
            if not target or re.match(r"[a-z]+://", target):
                continue
            links += 1
            if not (doc.parent / target).exists():
                failures.append(f"broken link: {doc.name}: {target}")
    migration_sql = (HERE / "database-migrations.sql").read_text()
    final_sql = (HERE / "database-schema.sql").read_text()
    if schema(migration_sql) != schema(final_sql):
        failures.append("migrations and final schema differ")
    tables, indexes = schema(final_sql)
    if set(tables) != {"schema_version", "coinPair", "order", "profit"}:
        failures.append("unexpected table set")
    if not any(c[1] == "startTs" for c in tables["profit"]):
        failures.append("migration 10 profit.startTs missing")
    if any("grid" in c[1].lower() or c[1] == "buyIndex" for c in tables["coinPair"]):
        failures.append("removed grid columns remain")
    if len(indexes) != 3:
        failures.append("unexpected explicit index count")
    manifest = json.loads((HERE / "program-inventory.json").read_text())
    entries = manifest["modules"] + manifest["supporting_assets"]
    if len(manifest["modules"]) != manifest["module_count"]:
        failures.append("module count mismatch")
    if args.sample.exists():
        found = {p.relative_to(args.sample).as_posix() for app in ("astro-core", "astro-server") for p in (args.sample / app).rglob("*.jsc")}
        expected = {e["path"] for e in manifest["modules"]}
        if found != expected:
            failures.append("sample module set differs from inventory")
        for e in entries:
            p = args.sample / e["path"]
            if not p.exists() or p.stat().st_size != e["size"] or hashlib.sha256(p.read_bytes()).hexdigest() != e["sha256"]:
                failures.append(f"sample mismatch: {e['path']}")
        print(f"CHECK sample hashes: {len(entries)} files")
    else:
        print("SKIP sample hashes: local release is absent")
    if args.dumps:
        for e in manifest["modules"]:
            p = args.dumps / (e["path"][:-4].replace("/", "__") + ".txt")
            if not p.exists():
                failures.append(f"missing dump: {e['path']}")
                continue
            raw = p.read_text()
            if "rejected false" not in raw or raw.count("=== FUNCTION") != e["functions"]:
                failures.append(f"dump acceptance/function count: {e['path']}")
        raw = (args.dumps / "astro-core__src__database__migrations.txt").read_text()
        # The former dumper missed these root-level literals and truncated v10.
        literals = re.findall(r"^DebugPrint: [^\n]*\[String\][^\n]*: (?:u?#)(.*)$", raw, re.M)
        def decode(value):
            return re.sub(r"\\(?:u([0-9a-fA-F]{4})|x([0-9a-fA-F]{2}))", lambda m: chr(int(m[1] or m[2], 16)), value)
        sql_literals = [decode(s) for s in literals if "CREATE TABLE" in s or "ALTER TABLE" in s or "CREATE INDEX" in s]
        # Migration 7 is short ASCII, so V8 prints it completely inline.
        ascii_sql = re.findall(r"<String\[\d+\]: #(.*?ALTER TABLE coinPair ADD COLUMN aMaxPos.*?)>", raw)
        if len(ascii_sql) == 1:
            sql_literals.insert(6, ascii_sql[0].replace(r"\n", "\n"))
        if len(sql_literals) != 10:
            failures.append(f"expected 10 expanded migration SQL literals, got {len(sql_literals)}")
        elif schema("\n".join(sql_literals)) != schema(final_sql):
            failures.append("decoded sample SQL differs from documented schema")
        print(f"CHECK disassembly: {len(manifest['modules'])} modules and 10 migration literals")
    print(f"CHECK links: {links}; schema: 10 migrations, 4 tables, 3 indexes")
    for failure in failures:
        print("FAIL", failure)
    print(f"RESULT {'FAIL' if failures else 'PASS'} ({len(failures)} failures)")
    return bool(failures)


if __name__ == "__main__":
    raise SystemExit(main())
