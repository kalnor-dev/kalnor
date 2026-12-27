import os, subprocess, sys, tempfile, unittest
from decimal import Decimal
import csvsum

ROWS = [
    {"K": "b", "B": "1.234,50"},
    {"K": "a", "B": "10,25"},
    {"K": "b", "B": "-34,50"},
    {"K": "a", "B": ""},
    {"K": "c", "B": "kaputt"},
    {"K": "a", "B": " 0,75 "},
]


class AggTest(unittest.TestCase):
    def test_summen(self):
        summen, skip = csvsum.aggregate(ROWS, "K", "B")
        self.assertEqual(list(summen), ["a", "b"])
        self.assertEqual(summen["a"], Decimal("11.00"))
        self.assertEqual(summen["b"], Decimal("1200.00"))
        self.assertIsInstance(summen["a"], Decimal)
        self.assertEqual(skip, 1)

    def test_leer(self):
        self.assertEqual(csvsum.aggregate([], "K", "B"), ({}, 0))


class CliTest(unittest.TestCase):
    def test_cli(self):
        with tempfile.TemporaryDirectory() as d:
            pfad = os.path.join(d, "x.csv")
            with open(pfad, "w", encoding="utf-8") as f:
                f.write("Kategorie;Betrag\nEssen;1.000,50\nEssen;234,00\nMiete;800,00\nX;?\n")
            r = subprocess.run([sys.executable, "-B", "csvsum.py", pfad, "--key", "Kategorie", "--value", "Betrag"],
                               capture_output=True, text=True)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(r.stdout.splitlines(), ["Essen;1234,50", "Miete;800,00"])
        self.assertIn("1", r.stderr)
