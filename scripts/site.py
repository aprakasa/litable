# Builds the website from `site` into `dist/site`.
# Usage: python scripts/site.py [version]
# Without a version, it takes the one in Cargo.toml.
import json
import re
import shutil
import sys
from datetime import date
from html import unescape
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SITE = ROOT / "site"
OUT = ROOT / "dist" / "site"
URL = "https://aprakasa.github.io/litable/"
REPOSITORY = "https://github.com/aprakasa/litable"


def cargo_version():
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    return re.search(r'^version = "(.+)"$', text, re.M)[1]


def plain(html):
    return " ".join(unescape(re.sub(r"<[^>]+>", "", html)).split())


def structured_data(html, version):
    """Describes the page for search engines, with the texts that visitors see."""
    description = re.search(r'<meta name="description" content="([^"]+)"', html)[1]
    questions = re.findall(r"<summary>(.*?)</summary>\s*<p>(.*?)</p>", html, re.S)
    features = re.findall(r"<dt>.*?</dt><dd>(.*?)</dd>", html, re.S)
    assert questions and features, "the page lost its questions or features"
    person = {"@type": "Person", "@id": f"{URL}#author", "name": "Arya Prakasa", "url": "https://github.com/aprakasa"}
    author = {"@id": person["@id"]}
    app = {
        "@type": "SoftwareApplication",
        "@id": f"{URL}#app",
        "name": "Litable",
        "url": URL,
        "description": unescape(description),
        "applicationCategory": "DeveloperApplication",
        "operatingSystem": "Windows 10, macOS 13, Linux",
        "softwareVersion": version,
        "downloadUrl": f"{REPOSITORY}/releases/tag/v{version}",
        "releaseNotes": f"{REPOSITORY}/releases/tag/v{version}",
        "license": "https://opensource.org/license/mit",
        "image": f"{URL}img/preview.png",
        "screenshot": f"{URL}img/app-light.webp",
        "featureList": [plain(feature) for feature in features],
        "inLanguage": ["en", "id", "es", "fr", "pt-BR", "zh-Hans", "ja"],
        "isAccessibleForFree": True,
        "offers": {"@type": "Offer", "price": 0, "priceCurrency": "USD"},
        "author": author,
        "sameAs": REPOSITORY,
    }
    site = {
        "@type": "WebSite",
        "@id": f"{URL}#site",
        "url": URL,
        "name": "Litable",
        "inLanguage": "en",
        "publisher": author,
        "about": {"@id": app["@id"]},
    }
    faq = {
        "@type": "FAQPage",
        "@id": f"{URL}#questions",
        "isPartOf": {"@id": site["@id"]},
        "mainEntity": [
            {"@type": "Question", "name": plain(question), "acceptedAnswer": {"@type": "Answer", "text": plain(answer)}}
            for question, answer in questions
        ],
    }
    data = {"@context": "https://schema.org", "@graph": [site, app, faq, person]}
    text = json.dumps(data, ensure_ascii=False, separators=(",", ":")).replace("</", "<\\/")
    return f'<script type="application/ld+json">{text}</script>'


def replace(html, old, new):
    assert html.count(old) == 1, f"{old} is not there exactly once"
    return html.replace(old, new)


def main():
    version = sys.argv[1].removeprefix("v") if len(sys.argv) > 1 else cargo_version()
    assert re.fullmatch(r"\d+\.\d+\.\d+", version), f"{version} is not a version"
    if OUT.exists():
        shutil.rmtree(OUT)
    # What goes into the page itself does not have to be loaded separately.
    inlined = shutil.ignore_patterns("index.html", "style.css", "page.js")
    shutil.copytree(SITE, OUT, ignore=inlined)

    html = (SITE / "index.html").read_text(encoding="utf-8")
    html = replace(html, "<!-- json-ld -->", structured_data(html, version))
    css = (SITE / "style.css").read_text(encoding="utf-8")
    css = re.sub(r"/\*.*?\*/", "", css, flags=re.S)
    css = re.sub(r"\s+", " ", css).strip()
    html = replace(html, '<link rel="stylesheet" href="style.css">', f"<style>{css}</style>")
    script = (SITE / "page.js").read_text(encoding="utf-8")
    html = replace(html, '<script src="page.js"></script>', f"<script>{script}</script>")
    html = html.replace("{{files}}", f"{REPOSITORY}/releases/download/v{version}/litable-{version}-")
    html = html.replace("{{version}}", version)
    assert "{{" not in html, "a placeholder is left"
    (OUT / "index.html").write_text(html, encoding="utf-8", newline="\n")

    sitemap = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">'
        f"<url><loc>{URL}</loc><lastmod>{date.today()}</lastmod></url></urlset>\n"
    )
    (OUT / "sitemap.xml").write_text(sitemap, encoding="utf-8", newline="\n")
    print(f"Litable {version}: {OUT}")


if __name__ == "__main__":
    main()
