"""Cut reference/<lang>/all.<ext> into one answer file per task:  python split_refs.py <out-dir>"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
out = sys.argv[1]
for lang, ext in (("py", "py"), ("iris", "iris")):
    os.makedirs(os.path.join(out, lang), exist_ok=True)
    name, buf = None, []

    def flush():
        if name:
            with open(os.path.join(out, lang, name + "." + ext), "w", encoding="utf-8", newline="\n") as f:
                f.write("".join(buf))

    for part in ("all", "large"):
        for line in open(os.path.join(HERE, "reference", lang, part + "." + ext), encoding="utf-8"):
            if line.startswith("# ---- "):
                flush()
                name, buf = line[7:].strip(), []
            elif name:
                buf.append(line)
        flush()
        name, buf = None, []
