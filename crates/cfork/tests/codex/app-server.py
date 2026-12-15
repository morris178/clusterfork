"""Answers about hooks as `codex app-server` does (codex-cli 0.177.4), as far as launch.rs asks."""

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


home = os.path.expanduser("~/.codex")
config = {}
if os.path.exists(f"{home}/config.toml"):
    config = tomllib.load(open(f"{home}/config.toml", "rb"))
args = sys.argv[1:]
flags = {}
for i, arg in enumerate(args):
    if arg == "-c":
        key, value = args[i + 1].split("=", 1)
        at = flags
        for part in key.split(".")[:-1]:
            at = at.setdefault(part, {})
        at[key.split(".")[-1]] = tomllib.loads(f"x = {value}")["x"]
merge(config, flags)
state = config.get("hooks", {}).get("state", {})


def listed(file, source):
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
    return config.get("projects", {}).get(cwd, {}).get("trust_level") == "trusted"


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
        why = None if trusted(ask["params"]["cwd"]) else "not a trusted project"
        result = {"layers": [{"name": {"type": "project"}, "disabledReason": why}]}
    print(json.dumps({"method": "some/notification", "params": {}}))
    print(json.dumps({"id": ask["id"], "result": result}), flush=True)
