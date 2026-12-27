import unittest
from wc import count_words


class WcTest(unittest.TestCase):
    def test_zaehlen(self):
        self.assertEqual(count_words("a b a")["a"], 2)
