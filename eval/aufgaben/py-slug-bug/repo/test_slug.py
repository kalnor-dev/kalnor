import unittest
from slug import slugify


class SlugTest(unittest.TestCase):
    def test_einfach(self):
        self.assertEqual(slugify("Hallo Welt"), "hallo-welt")

    def test_sonderzeichen(self):
        self.assertEqual(slugify("  Hallo,   Welt!  "), "hallo-welt")
