import inspect, unittest
import settings


class Verhalten(unittest.TestCase):
    def test_server(self):
        self.assertEqual(settings.load_server('# c\n\n host = "a.b" \nport=9\nquatsch\n'),
                         {"host": "a.b", "port": 9})
        self.assertEqual(settings.load_server(""), {"host": "0.0.0.0", "port": 8080})

    def test_client(self):
        self.assertEqual(settings.load_client("retries=1\nurl=u=v"), {"url": "u=v", "retries": 1})

    def test_worker(self):
        self.assertEqual(settings.load_worker("debug=TRUE\nthreads = 4\nqueue=\"q\""),
                         {"queue": "q", "threads": 4, "debug": True})
        self.assertEqual(settings.load_worker("debug=nein")["debug"], False)

    def test_fehler(self):
        with self.assertRaises(ValueError):
            settings.load_server("port=abc")


class Struktur(unittest.TestCase):
    def test_parse_kv(self):
        import kv
        self.assertEqual(kv.parse_kv('a = "1"\n#x\n\nb=2=3\nc'), {"a": "1", "b": "2=3", "c": ""})

    def test_benutzt(self):
        quelle = inspect.getsource(settings)
        self.assertGreaterEqual(quelle.count("parse_kv("), 3)
        self.assertNotIn("splitlines", quelle)
        self.assertNotIn("partition", quelle)
