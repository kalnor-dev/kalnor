import unittest
from slug import slugify


class SlugTest(unittest.TestCase):
    def test_ziffern(self):
        self.assertEqual(slugify("Version 2 Release"), "version-2-release")
        self.assertEqual(slugify("2024"), "2024")

    def test_umlaute(self):
        self.assertEqual(slugify("Größe für Äpfel"), "groesse-fuer-aepfel")
        self.assertEqual(slugify("Öl"), "oel")

    def test_trenner(self):
        self.assertEqual(slugify("  --Hallo,   Welt!! "), "hallo-welt")
        self.assertEqual(slugify(""), "")
        self.assertEqual(slugify("!!!"), "")
