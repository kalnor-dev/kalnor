import csv
import sys


def read_rows(pfad):
    with open(pfad, newline="", encoding="utf-8") as f:
        return list(csv.DictReader(f, delimiter=";"))


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    rows = read_rows(argv[0])
    print(f"{len(rows)} Zeilen")
    return 0


if __name__ == "__main__":
    sys.exit(main())
