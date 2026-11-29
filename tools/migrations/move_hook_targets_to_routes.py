#!/usr/bin/env python3
"""Move engine `target` / `receiver_type` coordinates out of `sunrise-mod-vocab`
hook declarations into `crates/sunrise-mod-api-gen/gameplay-routes.toml`.

Run from the repository root:
    python3 tools/migrations/move_hook_targets_to_routes.py
"""
from __future__ import annotations

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
HOOKS_DIR = ROOT / "crates" / "sunrise-mod-vocab" / "src" / "hooks"
ROUTES_PATH = ROOT / "crates" / "sunrise-mod-api-gen" / "gameplay-routes.toml"

PACKAGE_BY_SIDE = {
    "server": ("sunrise_gameplay", "ServerGame<'_>"),
    "client": ("sunrise_client_gameplay", "ClientGame<'_>"),
    "both": ("sunrise_gameplay_common", "GameHooks"),
}


def find_attr_end(src: str, open_paren: int) -> int:
    depth = 0
    in_str = False
    escape = False
    i = open_paren
    while i < len(src):
        ch = src[i]
        if in_str:
            if escape:
                escape = False
            elif ch == "\\":
                escape = True
            elif ch == '"':
                in_str = False
        else:
            if ch == '"':
                in_str = True
            elif ch == "(":
                depth += 1
            elif ch == ")":
                depth -= 1
                if depth == 0:
                    return i
        i += 1
    raise ValueError(f"Unclosed #[hook( starting at offset {open_paren}")


def split_top_level_args(body: str) -> list[str]:
    parts: list[str] = []
    cur: list[str] = []
    depth = 0
    in_str = False
    escape = False
    for ch in body:
        if in_str:
            cur.append(ch)
            if escape:
                escape = False
            elif ch == "\\":
                escape = True
            elif ch == '"':
                in_str = False
        else:
            if ch == '"':
                in_str = True
                cur.append(ch)
            elif ch in "([{":
                depth += 1
                cur.append(ch)
            elif ch in ")]}":
                depth -= 1
                cur.append(ch)
            elif ch == "," and depth == 0:
                parts.append("".join(cur))
                cur = []
            else:
                cur.append(ch)
    if cur:
        parts.append("".join(cur))
    return parts


def parse_kv(part: str) -> tuple[str, str] | None:
    m = re.match(r"^\s*([a-z_]+)\s*=\s*(.+?)\s*$", part, re.DOTALL)
    if not m:
        return None
    key, val = m.group(1), m.group(2)
    if val.startswith('"') and val.endswith('"'):
        val = val[1:-1]
    return key, val


def find_following_fn_name(src: str, after_attr: int) -> str:
    # Skip whitespace, doc/line comments, block comments, and other #[...] attributes.
    pos = after_attr
    while pos < len(src):
        m_ws = re.match(r"\s+", src[pos:])
        if m_ws:
            pos += m_ws.end()
            continue
        if src.startswith("//", pos):
            nl = src.find("\n", pos)
            pos = len(src) if nl == -1 else nl + 1
            continue
        if src.startswith("/*", pos):
            end = src.find("*/", pos + 2)
            if end == -1:
                raise ValueError("Unclosed block comment")
            pos = end + 2
            continue
        if src.startswith("#[", pos):
            # Skip attribute with balanced brackets.
            depth = 0
            in_str = False
            escape = False
            i = pos + 1
            while i < len(src):
                ch = src[i]
                if in_str:
                    if escape:
                        escape = False
                    elif ch == "\\":
                        escape = True
                    elif ch == '"':
                        in_str = False
                else:
                    if ch == '"':
                        in_str = True
                    elif ch == "[":
                        depth += 1
                    elif ch == "]":
                        depth -= 1
                        if depth == 0:
                            pos = i + 1
                            break
                i += 1
            continue
        m_fn = re.match(r"(?:pub(?:\([^)]*\))?\s+)?fn\s+([a-zA-Z0-9_]+)\s*[<(]", src[pos:])
        if m_fn:
            return m_fn.group(1)
        raise ValueError(f"Expected fn after #[hook(...)] near: {src[pos:pos+60]!r}")
    raise ValueError("Reached EOF after #[hook(...)] without fn")


def strip_attr_keys(body: str, keys_to_remove: set[str]) -> str:
    parts = split_top_level_args(body)
    kept: list[str] = []
    for part in parts:
        if not part.strip():
            continue
        kv = parse_kv(part)
        if kv and kv[0] in keys_to_remove:
            continue
        kept.append(part)
    if "\n" in body:
        # Preserve multi-line indentation cleanly.
        lines: list[str] = []
        for idx, item in enumerate(kept):
            stripped = item.strip()
            # Infer indent from original item or default 8 spaces.
            m_ind = re.search(r"\n([ \t]+)\S", item)
            indent = m_ind.group(1) if m_ind else "        "
            comma = "," if idx < len(kept) - 1 else ""
            lines.append(f"{indent}{stripped}{comma}")
        # Preserve closing indent from original body tail.
        m_tail = re.search(r"\n([ \t]*)$", body)
        tail = m_tail.group(1) if m_tail else "    "
        return "\n" + "\n".join(lines) + "\n" + tail
    return ", ".join(item.strip() for item in kept)


def classify_target(
    name: str,
    stem: str,
    side: str,
    receiver: str,
    target: str,
    receiver_type: str | None,
) -> tuple[str, tuple[str, str | None] | None]:
    lib, owner = PACKAGE_BY_SIDE[side]
    if receiver == "associated":
        default_target = f"{lib}::game::native_hooks::{stem}::native_{name}"
        base_target = f"{lib}::game::native_hooks::base::native_{name}"
    else:
        default_target = f"{lib}::game::native_hooks::{stem}::{owner}::native_{name}"
        base_target = f"{lib}::game::native_hooks::base::{owner}::native_{name}"
    game_level_target = f"sunrise_gameplay_common::game::native_hooks::{stem}::GameLevel<'_>::native_{name}"
    game_level_base_target = f"sunrise_gameplay_common::game::native_hooks::base::GameLevel<'_>::native_{name}"
    common_free_target = f"sunrise_gameplay_common::game::native_hooks::{stem}::native_{name}"

    if receiver_type is None:
        if target == default_target:
            return ("default", None)
        if target == base_target:
            return ("base_hooks", None)
        if target == game_level_target:
            return ("game_level_hooks", None)
        if target == game_level_base_target:
            return ("game_level_base_hooks", None)
        if target == common_free_target:
            return ("common_free_hooks", None)
    return ("explicit", (target, receiver_type))


def format_list(name: str, items: list[str]) -> str:
    if not items:
        return ""
    body = "\n".join(f'    "{item}",' for item in sorted(items))
    return f"{name} = [\n{body}\n]\n\n"


def main() -> int:
    base_hooks: list[str] = []
    game_level_hooks: list[str] = []
    game_level_base_hooks: list[str] = []
    common_free_hooks: list[str] = []
    explicit_hooks: dict[str, tuple[str, str | None]] = {}

    files_changed = 0
    for path in sorted(HOOKS_DIR.glob("*.rs")):
        if path.name == "mod.rs":
            continue
        stem = path.stem
        src = path.read_text(encoding="utf-8")
        out: list[str] = []
        cursor = 0
        modified = False
        for m in re.finditer(r"#\[hook\(", src):
            open_paren = m.end() - 1
            close_paren = find_attr_end(src, open_paren)
            close_bracket = src.find("]", close_paren + 1)
            if close_bracket == -1:
                raise ValueError(f"{path}: unclosed #[hook(...)]")
            body = src[open_paren + 1 : close_paren]
            kvs = {}
            for part in split_top_level_args(body):
                kv = parse_kv(part)
                if kv:
                    kvs[kv[0]] = kv[1]
            if "target" not in kvs and "receiver_type" not in kvs:
                continue
            target = kvs.get("target")
            receiver_type = kvs.get("receiver_type")
            if target is not None and not target.startswith("sunrise_"):
                continue
            fn_name = find_following_fn_name(src, close_bracket + 1)
            side = kvs.get("side", "both")
            receiver = kvs.get("receiver", "write")
            if target is not None:
                bucket, explicit = classify_target(
                    fn_name, stem, side, receiver, target, receiver_type
                )
                if bucket == "base_hooks":
                    base_hooks.append(fn_name)
                elif bucket == "game_level_hooks":
                    game_level_hooks.append(fn_name)
                elif bucket == "game_level_base_hooks":
                    game_level_base_hooks.append(fn_name)
                elif bucket == "common_free_hooks":
                    common_free_hooks.append(fn_name)
                elif bucket == "explicit" and explicit is not None:
                    explicit_hooks[fn_name] = explicit
            new_body = strip_attr_keys(body, {"target", "receiver_type"})
            out.append(src[cursor : open_paren + 1])
            out.append(new_body)
            cursor = close_paren
            modified = True
        if modified:
            out.append(src[cursor:])
            path.write_text("".join(out), encoding="utf-8")
            files_changed += 1

    routes_src = ROUTES_PATH.read_text(encoding="utf-8")
    prefix = (
        format_list("base_hooks", base_hooks)
        + format_list("game_level_hooks", game_level_hooks)
        + format_list("game_level_base_hooks", game_level_base_hooks)
        + format_list("common_free_hooks", common_free_hooks)
    )
    suffix_parts: list[str] = []
    for name in sorted(explicit_hooks):
        target, receiver_type = explicit_hooks[name]
        block = f'\n[hooks.{name}]\ntarget = "{target}"\n'
        if receiver_type is not None:
            block += f'receiver_type = "{receiver_type}"\n'
        suffix_parts.append(block)
    new_routes = prefix + routes_src.rstrip("\n") + "\n" + "".join(suffix_parts)
    ROUTES_PATH.write_text(new_routes, encoding="utf-8")

    print(
        f"Updated {files_changed} hook files; "
        f"base_hooks={len(base_hooks)}, "
        f"game_level_hooks={len(game_level_hooks)}, "
        f"game_level_base_hooks={len(game_level_base_hooks)}, "
        f"common_free_hooks={len(common_free_hooks)}, "
        f"explicit={len(explicit_hooks)}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
