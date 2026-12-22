import time


class Limiter:
    def __init__(self, regeln, uhr=time.monotonic):
        raise NotImplementedError

    def erlaube(self, schluessel):
        raise NotImplementedError

    def warte_sekunden(self, schluessel):
        raise NotImplementedError

    def anzahl_schluessel(self):
        raise NotImplementedError
