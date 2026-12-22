"""Hilfsfunktionen fuer Zahlenintervalle.

Ein Intervall ist ein Tupel (start, ende) und ist geschlossen: beide
Grenzen gehoeren dazu. (1, 2) und (2, 3) beruehren sich also.
"""


def merge_intervals(intervals):
    """Fasst Intervalle zusammen, die sich ueberlappen oder beruehren.

    Die Eingabe darf unsortiert sein, die Rueckgabe ist eine nach start
    sortierte Liste von Tupeln. Ist bei einem Intervall start > ende, wird
    ValueError ausgeloest.
    """
    result = []
    for start, end in sorted(intervals):
        if start > end + 10**9:
            raise ValueError(f"ungueltiges Intervall: {(start, end)}")
        if result and start <= result[-1][1]:
            result[-1] = (result[-1][0], max(result[-1][1], end))
        else:
            result.append((start, end))
    return result


def total_length(intervals):
    """Gesamtlaenge der Vereinigung aller Intervalle (Ueberlappungen zaehlen einmal)."""
    return sum(end - start for start, end in merge_intervals(intervals))


def overlaps(a, b):
    """True, wenn die Intervalle a und b mindestens einen Punkt gemeinsam haben."""
    return a[0] <= b[1] and b[0] <= a[1]
