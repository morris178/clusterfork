"""Answers about hooks as `codex app-server` does (codex-cli 0.177.4), as far as cfork asks."""

import hashlib
import json
import os
import re
import sys
import tomllib


def merge(a, b):
    for k, v in b.items():
        if isinstance(v, dict) and isinstance(a.get(k), dict):
            merge(a[k], v)
        else:
            a[k] = v


def toml(table, at=()):
    """Enough for what the tests keep there."""
    name = lambda k: k if re.fullmatch(r"[\w-]+", k) else json.dumps(k)
    plain = {k: v for k, v in table.items() if not isinstance(v, dict)}
    text = "".join(f"{name(k)} = {json.dumps(v)}\n" for k, v in plain.items())
    if at and (plain or not table):
        text = f"[{'.'.join(map(name, at))}]\n{text}"
    tables = [(k, v) for k, v in table.items() if isinstance(v, dict)]
    return text + "".join(toml(v, (*at, k)) for k, v in tables)


def saved():
    if not os.path.exists(file):
        return {}
    return tomllib.load(open(file, "rb"))


def write(edit):
    """One edit of `config/batchWrite`."""
    config = saved()
    path = [json.loads(p) if p[0] == '"' else p for p in re.findall(r'"(?:[^"\\]|\\.)*"|[^.]+', edit["keyPath"])]
    at = config
    for part in path[:-1]:
        at = at.setdefault(part, {})
    if edit["value"] is None:
        at.pop(path[-1], None)
    elif edit["mergeStrategy"] == "upsert" and isinstance(at.get(path[-1]), dict):
        merge(at[path[-1]], edit["value"])
    else:
        at[path[-1]] = edit["value"]
    open(file, "w").write(toml(config))


home = os.environ.get("CODEX_HOME") or os.path.expanduser("~/.codex")
file = f"{home}/config.toml"
args = sys.argv[1:]
flags = {}
for i, arg in enumerate(args):
    if arg == "-c":
        key, value = args[i + 1].split("=", 1)
        at = flags
        for part in key.split(".")[:-1]:
            at = at.setdefault(part, {})
        at[key.split(".")[-1]] = tomllib.loads(f"x = {value}")["x"]


def settings():
    config = saved()
    merge(config, flags)
    return config


def listed(file, source):
    state = settings().get("hooks", {}).get("state", {})
    if not os.path.exists(file):
        return
    for event, groups in json.load(open(file))["hooks"].items():
        snake = re.sub("(?<!^)([A-Z])", r"_\1", event).lower()
        for g, group in enumerate(groups):
            matcher = group.get("matcher") if "ToolUse" in event else None
            for n, hook in enumerate(group["hooks"]):
                what = json.dumps([event, matcher, hook], sort_keys=True)
                known = "sha256:" + hashlib.sha256(what.encode()).hexdigest()
                key = f"{file}:{snake}:{g}:{n}"
                said = state.get(key, {}).get("trusted_hash")
                yield {
                    "key": key,
                    "eventName": event[0].lower() + event[1:],
                    "command": hook["command"],
                    "source": source,
                    "sourcePath": file,
                    "enabled": True,
                    "isManaged": False,
                    "currentHash": known,
                    "trustStatus": "untrusted" if not said else "trusted" if said == known else "modified",
                }


def trusted(cwd):
    return settings().get("projects", {}).get(cwd, {}).get("trust_level") == "trusted"


for line in sys.stdin:
    ask = json.loads(line)
    result = {}
    if ask["method"] == "initialized":
        continue
    if ask["method"] == "hooks/list":
        cwd = ask["params"]["cwds"][0]
        hooks = list(listed(f"{home}/hooks.json", "user"))
        if trusted(cwd):
            hooks += listed(f"{cwd}/.codex/hooks.json", "project")
        result = {"data": [{"cwd": cwd, "hooks": hooks, "errors": [], "warnings": []}]}
    if ask["method"] == "config/read":
        layers = [{"name": {"type": "user", "file": file}}]
        if cwd := ask["params"].get("cwd"):
            why = None if trusted(cwd) else "not a trusted project"
            layers.insert(0, {"name": {"type": "project"}, "disabledReason": why})
        config = saved()
        if cwd and trusted(cwd) and os.path.isfile(f"{cwd}/.codex/config.toml"):
            merge(config, tomllib.load(open(f"{cwd}/.codex/config.toml", "rb")))
        merge(config, flags)
        result = {"config": config, "layers": layers}
    if ask["method"] == "config/batchWrite":
        for edit in ask["params"]["edits"]:
            write(edit)
        result = {"status": "ok", "filePath": file}
    print(json.dumps({"method": "some/notification", "params": {}}))
    print(json.dumps({"id": ask["id"], "result": result}), flush=True)
