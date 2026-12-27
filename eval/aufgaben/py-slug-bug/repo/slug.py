import re


def slugify(text):
    """Macht aus einem Titel einen URL-tauglichen Slug."""
    text = text.lower()
    text = re.sub(r"[^a-z]+", "-", text)
    return text.strip("-")
