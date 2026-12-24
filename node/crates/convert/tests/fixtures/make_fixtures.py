"""Builds the convert crate's committed test fixtures.

    uv run --with python-docx --with python-pptx --with openpyxl --with pypdf \
        --with msoffcrypto-tool --with reportlab --with pillow \
        python make_fixtures.py

LibreOffice (`soffice` or the snap's `libreoffice`) converts the Office files
into the legacy and OpenDocument formats, so those are real LibreOffice
output, not hand-built. Run from this directory; the work directory is
under it because the LibreOffice snap cannot see /tmp.

Every fact a test looks for is a distinctive token (FACT-...), so a test can
check that it survived conversion and where.
"""
from __future__ import annotations

import copy
import io
import os
import shutil
import subprocess
import zipfile
from email.message import EmailMessage
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORK = HERE / ".work"


def soffice() -> str:
    for c in ("soffice", "libreoffice", "/snap/bin/libreoffice"):
        if shutil.which(c):
            return c
    raise SystemExit("LibreOffice not found")


def lo_convert(src: Path, fmt: str, out_name: str) -> None:
    WORK.mkdir(exist_ok=True)
    w = WORK / src.name
    if src.resolve() != w.resolve():
        shutil.copy(src, w)
    subprocess.run([soffice(), "--headless", "--convert-to", fmt, "--outdir", str(WORK), str(w)],
                   check=True, capture_output=True, timeout=180)
    produced = WORK / (w.stem + "." + fmt.split(":")[0])
    shutil.move(produced, HERE / out_name)


def patch_zip(path: Path, edits: dict[str, callable]) -> None:
    """Rewrites members of a zip through functions of their text."""
    buf = io.BytesIO()
    with zipfile.ZipFile(path) as zin, zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zout:
        names = zin.namelist()
        for n in names:
            data = zin.read(n)
            if n in edits:
                data = edits.pop(n)(data.decode("utf-8")).encode("utf-8")
            zout.writestr(n, data)
        for n, f in edits.items():
            zout.writestr(n, f(None).encode("utf-8"))
    path.write_bytes(buf.getvalue())


W = 'xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"'


def make_docx() -> Path:
    import docx
    from docx.enum.section import WD_SECTION  # noqa: F401

    d = docx.Document()
    d.add_heading("FACT-TITLE Quarterly report", 1)
    d.add_paragraph("FACT-BODY The body paragraph mentions the Halvorsen depot.")
    d.add_heading("FACT-H2 Second section", 2)
    d.add_paragraph("FACT-LIST-A first item", style="List Bullet")
    d.add_paragraph("FACT-LIST-B second item", style="List Bullet")
    t = d.add_table(rows=3, cols=2)
    t.style = "Table Grid"
    for r, row in enumerate([("Supplier", "Fee"), ("FACT-ROW1 Ostrava Couriers", "12,400 EUR"), ("Nested", "")]):
        for c, v in enumerate(row):
            t.rows[r].cells[c].text = v
    inner = t.rows[2].cells[1].add_table(rows=2, cols=2)
    inner.rows[0].cells[0].text = "FACT-NESTED-1"
    inner.rows[0].cells[1].text = "inner b"
    inner.rows[1].cells[0].text = "inner c"
    inner.rows[1].cells[1].text = "inner d"
    p = d.add_paragraph("FACT-COMMENTED paragraph with a comment.")
    try:
        d.add_comment(p.runs[0], text="FACT-COMMENT reviewer remark", author="Reviewer One")
    except AttributeError:  # python-docx < 1.2
        pass
    d.add_paragraph("FACT-FOOTNOTE-ANCHOR paragraph with a footnote")
    d.add_paragraph("MARKER-SDT")
    d.add_paragraph("MARKER-TXBX")
    s = d.sections[0]
    s.header.paragraphs[0].text = "FACT-HEADER Procurement file PF-1234"
    s.footer.paragraphs[0].text = "FACT-FOOTER Retention class RC-77"
    s.different_first_page_header_footer = True
    s.first_page_header.paragraphs[0].text = "FACT-FIRST-HEADER cover page"
    path = HERE / "rich.docx"
    d.save(str(path))

    sdt = ('<w:sdt><w:sdtPr><w:alias w:val="Client"/></w:sdtPr><w:sdtContent><w:p><w:r>'
           '<w:t>FACT-SDT content control text</w:t></w:r></w:p></w:sdtContent></w:sdt>')
    txbx = ('<w:p><w:r><mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006">'
            '<mc:Choice Requires="wps"><w:drawing><wp:anchor xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing">'
            '<a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData>'
            '<wps:wsp xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"><wps:txbx>'
            '<w:txbxContent><w:p><w:r><w:t>FACT-TEXTBOX once only</w:t></w:r></w:p></w:txbxContent>'
            '</wps:txbx></wps:wsp></a:graphicData></a:graphic></wp:anchor></w:drawing></mc:Choice>'
            '<mc:Fallback><w:pict><v:shape xmlns:v="urn:schemas-microsoft-com:vml"><v:textbox><w:txbxContent>'
            '<w:p><w:r><w:t>FACT-TEXTBOX once only</w:t></w:r></w:p></w:txbxContent></v:textbox></v:shape></w:pict>'
            '</mc:Fallback></mc:AlternateContent></w:r></w:p>')
    ins_del = ('<w:p><w:ins w:id="90" w:author="x"><w:r><w:t>FACT-INSERTED </w:t></w:r></w:ins>'
               '<w:del w:id="91" w:author="x"><w:r><w:delText>DELETED-TEXT-MUST-NOT-APPEAR</w:delText></w:r></w:del></w:p>')
    fn_ref = '<w:r><w:footnoteReference w:id="1"/></w:r>'

    def doc(x: str) -> str:
        x = x.replace("<w:p><w:r><w:t>MARKER-SDT</w:t></w:r></w:p>", sdt + ins_del)
        x = x.replace("<w:p><w:r><w:t>MARKER-TXBX</w:t></w:r></w:p>", txbx)
        x = x.replace("FACT-FOOTNOTE-ANCHOR paragraph with a footnote</w:t></w:r>",
                      "FACT-FOOTNOTE-ANCHOR paragraph with a footnote</w:t></w:r>" + fn_ref)
        return x

    footnotes = (f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:footnotes {W}>'
                 '<w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>'
                 '<w:footnote w:type="continuationSeparator" w:id="0"><w:p><w:r><w:continuationSeparator/></w:r></w:p></w:footnote>'
                 '<w:footnote w:id="1"><w:p><w:r><w:t>FACT-FOOTNOTE text of the note</w:t></w:r></w:p></w:footnote></w:footnotes>')

    def rels(x: str) -> str:
        return x.replace("</Relationships>",
                         '<Relationship Id="rIdFn1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/></Relationships>')

    def ct(x: str) -> str:
        return x.replace("</Types>", '<Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/></Types>')

    patch_zip(path, {"word/document.xml": doc, "word/_rels/document.xml.rels": rels,
                     "[Content_Types].xml": ct, "word/footnotes.xml": lambda _: footnotes})
    return path


def make_pptx(chart: bool = True, path: Path | None = None) -> Path:
    from pptx import Presentation
    from pptx.chart.data import CategoryChartData
    from pptx.enum.chart import XL_CHART_TYPE
    from pptx.util import Inches, Pt

    pres = Presentation()
    s = pres.slides.add_slide(pres.slide_layouts[1])
    s.shapes.title.text = "FACT-SLIDE1-TITLE Pilot programme"
    s.placeholders[1].text = "FACT-SLIDE1-BODY The cohort is large."
    s.notes_slide.notes_text_frame.text = "FACT-NOTES1 the Brorkluck cohort has 887 participants"

    s = pres.slides.add_slide(pres.slide_layouts[5])
    s.shapes.title.text = "FACT-SLIDE2-TITLE Sites"
    tbl = s.shapes.add_table(3, 2, Inches(1), Inches(2), Inches(6), Inches(2)).table
    for r, row in enumerate([("Region", "Sites"), ("FACT-TROW Pylsturk", "11"), ("Verheath", "22")]):
        for c, v in enumerate(row):
            tbl.cell(r, c).text = v
    s.notes_slide.notes_text_frame.text = "FACT-NOTES2 budget is 226 thousand"

    s = pres.slides.add_slide(pres.slide_layouts[6])
    g = s.shapes.add_group_shape()
    a = g.shapes.add_textbox(Inches(1), Inches(1), Inches(3), Inches(1))
    a.text_frame.text = "FACT-GROUP-A grouped text one"
    b = g.shapes.add_textbox(Inches(1), Inches(3), Inches(3), Inches(1))
    b.text_frame.text = "FACT-GROUP-B grouped text two"

    s = pres.slides.add_slide(pres.slide_layouts[5])
    s.shapes.title.text = "FACT-SLIDE4-TITLE Chart"
    if not chart:
        # LibreOffice embeds a large OLE workbook for a chart in .ppt.
        path = path or HERE / "rich.pptx"
        pres.save(str(path))
        return path
    cd = CategoryChartData()
    cd.categories = ["FACT-CAT-North", "South"]
    cd.add_series("FACT-SERIES Revenue", (1.0, 2.0))
    gf = s.shapes.add_chart(XL_CHART_TYPE.COLUMN_CLUSTERED, Inches(1), Inches(2), Inches(6), Inches(4), cd)
    gf.chart.has_title = True
    gf.chart.chart_title.text_frame.text = "FACT-CHART-TITLE Revenue by region"
    for p in gf.chart.chart_title.text_frame.paragraphs:
        for r in p.runs:
            r.font.size = Pt(14)
    path = path or HERE / "rich.pptx"
    pres.save(str(path))
    return path


def make_xlsx() -> Path:
    import openpyxl

    wb = openpyxl.Workbook()
    ws = wb.active
    ws.title = "Budget"
    for row in [("Item", "Amount"), ("FACT-CELL Halvorsen", 1200), ("Total", 1200)]:
        ws.append(row)
    ws2 = wb.create_sheet("Notes")
    ws2["B3"] = "FACT-SHEET2 note cell"
    path = HERE / "book.xlsx"
    wb.save(str(path))
    return path


def make_pdfs() -> None:
    from reportlab.lib.pagesizes import A4
    from reportlab.pdfgen import canvas

    # Two columns, a running header and a footer with page numbers.
    path = HERE / "columns.pdf"
    c = canvas.Canvas(str(path), pagesize=A4)
    w, h = A4
    for page in (1, 2, 3):
        c.setFont("Helvetica", 9)
        c.drawString(50, h - 40, "FACT-RUNNING-HEADER Annual review 2031")
        c.drawString(50, 30, f"FACT-RUNNING-FOOTER Edition CE-868 - page {page}")
        c.setFont("Helvetica-Bold", 18)
        c.drawString(50, h - 90, f"FACT-PDF-HEADING Page {page} overview")
        c.setFont("Helvetica", 10)
        for col, x in (("LEFT", 50), ("RIGHT", 310)):
            for i in range(12):
                c.drawString(x, h - 130 - 14 * i, f"{col}{page}-{i:02d} prose words that fill the column line")
        c.showPage()
    c.save()

    # An image-only page (a scan) after a text page.
    from PIL import Image, ImageDraw

    img = Image.new("RGB", (600, 200), "white")
    ImageDraw.Draw(img).text((20, 80), "SCANNED TEXT NOT A TEXT LAYER", fill="black")
    img_path = WORK / "scan.png"
    WORK.mkdir(exist_ok=True)
    img.save(img_path)
    path = HERE / "mixed_scan.pdf"
    c = canvas.Canvas(str(path), pagesize=A4)
    c.drawString(50, h - 60, "FACT-TEXT-PAGE this page has text")
    c.showPage()
    c.drawImage(str(img_path), 50, h - 300, 500, 166)
    c.showPage()
    c.save()
    only = HERE / "scan_only.pdf"
    c = canvas.Canvas(str(only), pagesize=(300, 120))
    c.drawImage(str(img_path), 0, 0, 300, 100)
    c.showPage()
    c.save()

    from pypdf import PdfReader, PdfWriter

    for name, user, owner in (("encrypted_user.pdf", "secret", "owner"), ("encrypted_owner_only.pdf", "", "owner")):
        r = PdfReader(str(HERE / "mixed_scan.pdf"))
        wr = PdfWriter()
        wr.append_pages_from_reader(r)
        wr.encrypt(user_password=user, owner_password=owner, algorithm="AES-128")
        with open(HERE / name, "wb") as f:
            wr.write(f)


def make_form_pdf() -> None:
    """A filled AcroForm: field values are not page text, so only the form walk finds them."""
    from reportlab.lib.pagesizes import A4
    from reportlab.pdfgen import canvas

    c = canvas.Canvas(str(HERE / "form_filled.pdf"), pagesize=A4)
    _, h = A4
    c.setFont("Helvetica", 11)
    c.drawString(50, h - 60, "FACT-FORM-TITLE Registration form")
    c.drawString(50, h - 100, "Applicant")
    f = c.acroForm
    f.textfield(name="applicant", tooltip="Applicant full name", value="FACT-FORM-ALICE Rivera", x=150, y=h - 108, width=250, height=20, forceBorder=True)
    c.drawString(50, h - 140, "City")
    f.textfield(name="city", value="FACT-FORM-LISBON", x=150, y=h - 148, width=250, height=20, forceBorder=True)
    c.drawString(50, h - 180, "Notes")
    f.textfield(name="notes", tooltip="Notes", value="", x=150, y=h - 188, width=250, height=20, forceBorder=True)
    c.drawString(50, h - 220, "Newsletter")
    f.checkbox(name="newsletter", tooltip="Subscribe to newsletter", checked=True, x=150, y=h - 228, size=16)
    c.showPage()
    c.save()


def make_mail() -> None:
    inner = EmailMessage()
    inner["From"] = "Inner Sender <inner@example.invalid>"
    inner["To"] = "a@example.invalid"
    inner["Subject"] = "FACT-INNER-SUBJECT forwarded note"
    inner.set_content("FACT-INNER-BODY text of the forwarded message.")

    m = EmailMessage()
    m["From"] = "Jörg Weißhäupl <joerg@example.invalid>"
    m["To"] = "Team <team@example.invalid>"
    m["Subject"] = "FACT-SUBJECT Kühlhalle Großröhrsdorf"
    m["Date"] = "Tue, 04 Mar 2031 09:12:00 +0000"
    m.set_content("FACT-MAIL-BODY Die Kühlhalle hielt nur 9 °C.\n\nZweiter Absatz.", charset="iso-8859-1", cte="quoted-printable")
    m.add_alternative("<html><body><p>FACT-HTML-ALT should not appear twice</p></body></html>", subtype="html")
    m.add_attachment(b"%PDF-1.4 fake", maintype="application", subtype="pdf", filename="FACT-ATTACHMENT.pdf")
    m.add_attachment(inner)
    (HERE / "message.eml").write_bytes(bytes(m))

    two = EmailMessage()
    two["From"] = "b@example.invalid"
    two["Subject"] = "FACT-MBOX-2 second message"
    two.set_content("FACT-MBOX-2-BODY")
    one = EmailMessage()
    one["From"] = "a@example.invalid"
    one["Subject"] = "FACT-MBOX-1 first message"
    one.set_content("FACT-MBOX-1-BODY\nFrom the start of a line, escaped in mbox.")
    with open(HERE / "box.mbox", "wb") as f:
        for msg in (one, two):
            f.write(b"From sender@example.invalid Tue Mar  4 09:12:00 2031\n")
            body = bytes(msg).replace(b"\nFrom ", b"\n>From ")
            f.write(body + b"\n")


def main() -> None:
    os.chdir(HERE)
    WORK.mkdir(exist_ok=True)
    docx_path = make_docx()
    pptx_path = make_pptx()
    xlsx_path = make_xlsx()
    lo_convert(docx_path, "doc", "rich.doc")
    lo_convert(docx_path, "odt", "rich.odt")
    lo_convert(docx_path, "rtf", "rich.rtf")
    lo_convert(make_pptx(chart=False, path=WORK / "rich_nochart.pptx"), "ppt", "rich.ppt")
    # Mostly zero padding: committed gzipped (650 kB to 30 kB).
    subprocess.run(["gzip", "-9", "-n", "-f", str(HERE / "rich.ppt")], check=True)
    lo_convert(pptx_path, "odp", "rich.odp")
    lo_convert(xlsx_path, "xls", "book.xls")
    lo_convert(xlsx_path, "ods", "book.ods")
    make_pdfs()
    make_form_pdf()
    make_form_pdf()
    make_mail()
    import msoffcrypto  # noqa: F401
    subprocess.run(["msoffcrypto-tool", "-e", "-p", "pass", str(docx_path), str(HERE / "encrypted.docx")], check=True)
    shutil.rmtree(WORK, ignore_errors=True)


if __name__ == "__main__":
    main()
