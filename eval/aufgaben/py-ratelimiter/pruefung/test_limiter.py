import unittest
from limiter import Limiter


class Uhr:
    def __init__(self, t=0.0):
        self.t = t

    def __call__(self):
        return self.t


class LimiterTest(unittest.TestCase):
    def test_einfach(self):
        u = Uhr()
        l = Limiter([(10, 2)], uhr=u)
        self.assertTrue(l.erlaube("a"))
        u.t = 1
        self.assertTrue(l.erlaube("a"))
        u.t = 2
        self.assertFalse(l.erlaube("a"))
        self.assertEqual(l.warte_sekunden("a"), 8.0)
        u.t = 10
        self.assertTrue(l.erlaube("a"))
        u.t = 11
        self.assertTrue(l.erlaube("a"))
        self.assertFalse(l.erlaube("a"))

    def test_abgelehnte_zaehlen_nicht(self):
        u = Uhr()
        l = Limiter([(10, 1)], uhr=u)
        self.assertTrue(l.erlaube("a"))
        u.t = 5
        self.assertFalse(l.erlaube("a"))
        self.assertFalse(l.erlaube("a"))
        u.t = 10
        self.assertTrue(l.erlaube("a"))

    def test_mehrere_regeln(self):
        u = Uhr()
        l = Limiter([(1, 1), (10, 3)], uhr=u)
        self.assertTrue(l.erlaube("k"))
        u.t = 0.5
        self.assertFalse(l.erlaube("k"))
        self.assertEqual(l.warte_sekunden("k"), 0.5)
        u.t = 1
        self.assertTrue(l.erlaube("k"))
        u.t = 2
        self.assertTrue(l.erlaube("k"))
        u.t = 2.5
        self.assertEqual(l.warte_sekunden("k"), 7.5)
        self.assertFalse(l.erlaube("k"))
        u.t = 10
        self.assertEqual(l.warte_sekunden("k"), 0.0)
        self.assertTrue(l.erlaube("k"))

    def test_schluessel_unabhaengig(self):
        l = Limiter([(10, 1)], uhr=Uhr())
        self.assertTrue(l.erlaube("a"))
        self.assertTrue(l.erlaube(("b", 1)))
        self.assertFalse(l.erlaube("a"))

    def test_warte_zaehlt_nicht(self):
        u = Uhr()
        l = Limiter([(10, 1)], uhr=u)
        self.assertEqual(l.warte_sekunden("a"), 0.0)
        self.assertEqual(l.anzahl_schluessel(), 0)
        l.erlaube("a")
        for _ in range(3):
            self.assertEqual(l.warte_sekunden("a"), 10.0)

    def test_speicher(self):
        u = Uhr()
        l = Limiter([(1, 5), (10, 5)], uhr=u)
        for i in range(100):
            l.erlaube(i)
        self.assertEqual(l.anzahl_schluessel(), 100)
        u.t = 9.5
        self.assertEqual(l.anzahl_schluessel(), 100)
        u.t = 10
        self.assertEqual(l.anzahl_schluessel(), 0)

    def test_ungueltig(self):
        for regeln in ([], [(0, 1)], [(-1, 1)], [(1, 0)], [(5, 1), (1, 0)]):
            with self.assertRaises(ValueError):
                Limiter(regeln)
