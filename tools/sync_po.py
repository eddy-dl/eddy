"""Keeps a translation (.po) in step with the UI's @tr strings: lists the
strings it's missing, and with --prune drops the entries no longer used.
No gettext needed.

    python3 tools/sync_po.py lang/fr/LC_MESSAGES/eddy-ui.po [--prune]
    python3 tools/sync_po.py lang/fr/LC_MESSAGES/eddy-ui.po --missing-json
    python3 tools/sync_po.py --template

`--missing-json` prints the missing ones as JSON ([msgid, msgid_plural or
null]), for filling them in. `--template` (re)writes lang/eddy-ui.pot, the
catalog a new translation starts from.
"""
import json
import pathlib
import re
import sys

STRING = r'"((?:[^"\\]|\\.)*)"'
# @tr("one" | "many" % n) or @tr("text", args...)
TR = re.compile(r'@tr\(\s*' + STRING + r'(?:\s*\|\s*' + STRING + r')?')


def ui_strings(root):
    found = {}
    for path in sorted(pathlib.Path(root).rglob("*.slint")):
        text = path.read_text(encoding="utf-8")
        for m in TR.finditer(text):
            found.setdefault(m.group(1), m.group(2))
    return found


def ui_locations(root):
    """Each string's first use, as "path:line", for the template's references."""
    found = {}
    for path in sorted(pathlib.Path(root).rglob("*.slint")):
        text = path.read_text(encoding="utf-8")
        for m in TR.finditer(text):
            found.setdefault(m.group(1), f"{path}:{text[: m.start()].count(chr(10)) + 1}")
    return found


def write_template(path="lang/eddy-ui.pot"):
    """The catalog a new translation starts from: every UI string, untranslated."""
    import datetime

    strings = ui_strings("ui")
    locations = ui_locations("ui")
    created = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M%z")
    header = (
        'msgid ""\nmsgstr ""\n'
        '"Project-Id-Version: eddy-ui\\n"\n'
        f'"POT-Creation-Date: {created}\\n"\n'
        '"PO-Revision-Date: YEAR-MO-DA HO:MI+ZONE\\n"\n'
        '"Last-Translator: FULL NAME <EMAIL@ADDRESS>\\n"\n'
        '"Language-Team: LANGUAGE <LL@li.org>\\n"\n'
        '"Language: \\n"\n'
        '"MIME-Version: 1.0\\n"\n'
        '"Content-Type: text/plain; charset=UTF-8\\n"\n'
        '"Content-Transfer-Encoding: 8bit\\n"\n'
        '"Plural-Forms: nplurals=2; plural=(n != 1);\\n"\n'
    )
    blocks = [header]
    for msgid, plural in strings.items():
        block = f"#: {locations[msgid]}\nmsgid \"{msgid}\"\n"
        if plural is not None:
            block += f'msgid_plural "{plural}"\nmsgstr[0] ""\nmsgstr[1] ""\n'
        else:
            block += 'msgstr ""\n'
        blocks.append(block.rstrip("\n"))
    pathlib.Path(path).write_text("\n\n".join(blocks) + "\n", encoding="utf-8")
    print(f"wrote {path}: {len(strings)} strings")


def parse_po(path):
    """Entries as (msgid, block text), header first."""
    blocks = re.split(r"\n\s*\n", pathlib.Path(path).read_text(encoding="utf-8").strip())
    entries = []
    for block in blocks:
        m = re.search(r'^msgid "((?:[^"\\]|\\.)*)"', block, re.M)
        entries.append((m.group(1) if m else None, block))
    return entries


def main():
    if "--template" in sys.argv[1:]:
        write_template()
        return
    po = sys.argv[1]
    flags = set(sys.argv[2:])
    strings = ui_strings("ui")
    entries = parse_po(po)
    have = {msgid for msgid, _ in entries if msgid}
    missing = [(s, p) for s, p in strings.items() if s not in have]
    unused = [msgid for msgid, _ in entries if msgid and msgid not in strings]
    if "--missing-json" in flags:
        print(json.dumps(missing, ensure_ascii=False, indent=1))
        return
    for s, p in missing:
        print("missing:", s if p is None else f"{s} | {p}")
    for s in unused:
        print("unused:", s)
    if "--prune" in flags and unused:
        kept = [block for msgid, block in entries if msgid is None or msgid in strings or msgid == ""]
        pathlib.Path(po).write_text("\n\n".join(kept) + "\n", encoding="utf-8")
        print(f"pruned {len(unused)}")
    print(f"{len(strings)} strings, {len(missing)} missing, {len(unused)} unused")


if __name__ == "__main__":
    main()
