import re
import sys
from collections import Counter


def count_words(text):
    return Counter(re.findall(r"\w+", text.lower()))


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if len(argv) != 1:
        print("Aufruf: wc.py DATEI", file=sys.stderr)
        return 2
    with open(argv[0], encoding="utf-8") as f:
        counts = count_words(f.read())
    for word, n in sorted(counts.items(), key=lambda kv: (-kv[1], kv[0])):
        print(f"{n} {word}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
