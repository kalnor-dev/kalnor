import os, subprocess, sys, tempfile, unittest


def lauf(*args, text="b a c a b a d\n"):
    with tempfile.TemporaryDirectory() as d:
        pfad = os.path.join(d, "t.txt")
        with open(pfad, "w", encoding="utf-8") as f:
            f.write(text)
        args = [pfad if a == "DATEI" else a for a in args]
        return subprocess.run([sys.executable, "-B", "wc.py", *args], capture_output=True, text=True)


class CliTest(unittest.TestCase):
    def test_ohne_top(self):
        r = lauf("DATEI")
        self.assertEqual(r.returncode, 0)
        self.assertEqual(r.stdout.splitlines(), ["3 a", "2 b", "1 c", "1 d"])

    def test_top_nach_datei(self):
        r = lauf("DATEI", "--top", "2")
        self.assertEqual(r.returncode, 0)
        self.assertEqual(r.stdout.splitlines(), ["3 a", "2 b"])

    def test_top_vor_datei(self):
        r = lauf("--top", "3", "DATEI")
        self.assertEqual(r.stdout.splitlines(), ["3 a", "2 b", "1 c"])

    def test_top_groesser_als_anzahl(self):
        r = lauf("--top", "50", "DATEI")
        self.assertEqual(len(r.stdout.splitlines()), 4)

    def test_ungueltig(self):
        for wert in ("0", "-1", "abc"):
            r = lauf("DATEI", "--top", wert)
            self.assertEqual(r.returncode, 2, wert)
            self.assertEqual(r.stdout, "")
            self.assertTrue(r.stderr.strip())
