"""Writes the tabular crate's workbook fixtures into testdata/fixtures (the outputs are committed).

Run from this crate's directory, in an environment that has openpyxl:
    uv run --with openpyxl python -I scripts/make_fixtures.py testdata/fixtures
"""
import datetime
import sys
import zipfile
from pathlib import Path

import openpyxl

out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)

# Merged two-row header, vertically merged category cells, and a hidden second sheet.
wb = openpyxl.Workbook()
ws = wb.active
ws.title = "Sales"
ws["A1"] = "Region"
ws.merge_cells("A1:A2")
ws["B1"] = "2030"
ws.merge_cells("B1:C1")
ws["D1"] = "2031"
ws.merge_cells("D1:E1")
for i, q in enumerate(["Q1", "Q2", "Q1", "Q2"]):
    ws.cell(row=2, column=2 + i, value=q)
data = [("North", 10, 20, 30, 40), ("North", 11, 21, 31, 41), ("South", 5, 6, 7, 8), ("South", 1, 2, 3, 4)]
for r, row in enumerate(data, 3):
    for c, v in enumerate(row, 1):
        if not (c == 1 and r in (4, 6)):
            ws.cell(row=r, column=c, value=v)
ws.merge_cells("A3:A4")
ws.merge_cells("A5:A6")
h = wb.create_sheet("Secret")
h.sheet_state = "hidden"
h.append(["k", "v"])
h.append(["a", 1])
wb.save(out / "merged.xlsx")

# One sheet: a title, a table with a total row and a note below, a second table stacked under it,
# a table beside the first; native dates, date-times and booleans.
wb = openpyxl.Workbook()
ws = wb.active
ws.title = "Report"
rows = [
    ["Inventory report 2031", None, None, None, None, None, None],
    [None] * 7,
    ["Item", "Qty", "Price (EUR)", "Checked", None, "Site", "Staff"],
    ["bolt", 100, 0.25, True, None, "Ghent", 12],
    ["nut", 250, 0.1, False, None, "Liege", 30],
    ["washer", 75, 0.05, True, None, "Namur", 8],
    ["Total", 425, None, None, None, None, None],
    [None] * 7,
    ["Prices exclude VAT.", None, None, None, None, None, None],
    [None] * 7,
    [None] * 7,
    ["Order", "Date", "Amount", None, None, None, None],
    ["O-1", datetime.date(2031, 1, 5), 12.5, None, None, None, None],
    ["O-2", datetime.datetime(2031, 2, 6, 0, 0), 7, None, None, None, None],
]
for r in rows:
    ws.append(r)
wb.save(out / "stacked.xlsx")

# A minimal OpenDocument spreadsheet, written by hand.
content = """<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
 office:version="1.2"><office:body><office:spreadsheet>
<table:table table:name="Fleet">
<table:table-row><table:table-cell office:value-type="string"><text:p>Vehicle</text:p></table:table-cell><table:table-cell office:value-type="string"><text:p>Km</text:p></table:table-cell></table:table-row>
<table:table-row><table:table-cell office:value-type="string"><text:p>van</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="1200"><text:p>1200</text:p></table:table-cell></table:table-row>
<table:table-row><table:table-cell office:value-type="string"><text:p>truck</text:p></table:table-cell><table:table-cell office:value-type="float" office:value="5400.5"><text:p>5400.5</text:p></table:table-cell></table:table-row>
</table:table></office:spreadsheet></office:body></office:document-content>"""
manifest = """<?xml version="1.0" encoding="UTF-8"?>
<manifest:manifest xmlns:manifest="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0" manifest:version="1.2">
<manifest:file-entry manifest:full-path="/" manifest:media-type="application/vnd.oasis.opendocument.spreadsheet"/>
<manifest:file-entry manifest:full-path="content.xml" manifest:media-type="text/xml"/>
</manifest:manifest>"""
with zipfile.ZipFile(out / "fleet.ods", "w") as z:
    z.writestr(zipfile.ZipInfo("mimetype"), "application/vnd.oasis.opendocument.spreadsheet", compress_type=zipfile.ZIP_STORED)
    z.writestr("content.xml", content)
    z.writestr("META-INF/manifest.xml", manifest)
print("ok")
