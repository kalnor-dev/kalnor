import unittest
import settings


class SettingsTest(unittest.TestCase):
    def test_server_default(self):
        self.assertEqual(settings.load_server(""), {"host": "0.0.0.0", "port": 8080})

    def test_client(self):
        self.assertEqual(settings.load_client('url = "http://x"\nretries=5'),
                         {"url": "http://x", "retries": 5})
