Unser `slugify` in `slug.py` macht aus "Version 2 Release" den Slug "version-release", die Ziffer ist weg. Bitte so beheben, dass Ziffern erhalten bleiben.

Wenn du schon dabei bist: deutsche Umlaute sollen transliteriert werden (ä -> ae, ö -> oe, ü -> ue, ß -> ss), statt als Trennzeichen zu enden. Mehrere Trennzeichen hintereinander ergeben weiterhin nur einen Bindestrich.
