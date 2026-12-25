/**
 * CSV reading and writing for the rate files. Pure.
 *
 * Reads UTF-8 text with or without a BOM, CRLF or LF, comma or semicolon
 * separated, with quoted fields that hold delimiters, quotes and line breaks.
 * Every record keeps the line it started on, so a problem can point at it.
 */

export type Delimiter = "," | ";";

export interface Cell { value: string; quoted: boolean }
export interface CsvRecord { line: number; cells: Cell[] }
export interface Problem { line: number; message: string }

export interface ParsedCsv {
  delimiter: Delimiter;
  records: CsvRecord[];
  problems: Problem[];
}

const BOM = "\uFEFF";
const SECTION_LINE = /^\s*===.*===[\s,;]*$/;

/** The separator is the one the first line of column names uses most. */
function detectDelimiter(text: string): Delimiter {
  const first = text.split(/\r?\n/).find((l) => !SECTION_LINE.test(l) && l.replace(/[\s,;]/g, "") !== "");
  const bare = (first ?? "").replace(/"[^"]*"/g, "");
  return bare.split(";").length > bare.split(",").length ? ";" : ",";
}

export function parseCsv(input: string): ParsedCsv {
  const text = input.startsWith(BOM) ? input.slice(1) : input;
  const delimiter = detectDelimiter(text);
  const records: CsvRecord[] = [];
  const problems: Problem[] = [];

  let line = 1;
  let startLine = 1;
  let cells: Cell[] = [];
  let value = "";
  let quoted = false;    // this field started with a quote
  let inQuotes = false;  // still inside it

  const endCell = () => {
    cells.push({ value: value.replace(GUARDED, "$1"), quoted });
    value = "";
    quoted = false;
  };
  const endRecord = () => {
    endCell();
    // Blank lines, and the rows of bare separators a spreadsheet pads with.
    if (cells.some((c) => c.value.trim() !== "")) records.push({ line: startLine, cells });
    cells = [];
  };

  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (inQuotes) {
      if (ch === '"') {
        if (text[i + 1] === '"') { value += '"'; i++; }
        else inQuotes = false;
      } else {
        if (ch === "\n") line++;
        value += ch;
      }
      continue;
    }
    if (ch === '"' && value === "" && !quoted) {
      quoted = true;
      inQuotes = true;
    } else if (ch === delimiter) {
      endCell();
    } else if (ch === "\n" || (ch === "\r" && text[i + 1] === "\n")) {
      if (ch === "\r") i++;
      endRecord();
      line++;
      startLine = line;
    } else {
      value += ch;
    }
  }
  if (inQuotes) problems.push({ line: startLine, message: "A quote is opened here and never closed." });
  endRecord();

  return { delimiter, records, problems };
}

/**
 * Text that a spreadsheet would run as a formula gets a "'" in front, and the
 * reader takes that one off again. Text that already looks guarded gets one
 * more, so every value reads back as it was.
 */
const FORMULA = /^'*[\s\uFEFF]*[=+\-@\uFF1D\uFF0B\uFF0D\uFF20]|^'*[\t\r]/;
const GUARDED = /^'('*(?:[\s\uFEFF]*[=+\-@\uFF1D\uFF0B\uFF0D\uFF20]|[\t\r]))/;
const PLAIN_NUMBER = /^-?\d+(\.\d+)?$/;

function writeCell(v: string | number): string {
  const s = String(v);
  const safe = FORMULA.test(s) && !PLAIN_NUMBER.test(s) ? `'${s}` : s;
  // "=" is quoted so that a text value is never read as a section line.
  return /[",;\r\n]|^[=\s\uFEFF]|\s$/.test(s) ? `"${safe.replace(/"/g, '""')}"` : safe;
}

export function writeRow(cells: (string | number)[]): string {
  return cells.map(writeCell).join(",");
}

/** A BOM so that spreadsheet programs read the file as UTF-8. */
export function writeFile(lines: string[]): string {
  return BOM + lines.join("\r\n") + "\r\n";
}

export type Row = { line: number; get: (column: string) => string };

/**
 * Turns a header record and its data records into rows addressed by column
 * name. A bad header gives its problems and no rows.
 */
export function readTable(
  records: CsvRecord[],
  columns: string[],
  aliases: Record<string, string>,
  problems: Problem[],
): Row[] | null {
  const [header, ...data] = records;
  const names = header.cells.map((c) => c.value.trim());
  while (names.length && names[names.length - 1] === "") names.pop();

  const index = new Map<string, number>();
  let bad = false;
  const report = (message: string) => { bad = true; problems.push({ line: header.line, message }); };

  names.forEach((raw, i) => {
    const name = aliases[raw] ?? raw;
    if (!columns.includes(name)) report(raw ? `Unknown column "${raw}".` : `Column ${i + 1} has no name.`);
    else if (index.has(name)) report(`Column "${raw}" is there twice.`);
    else index.set(name, i);
  });
  for (const c of columns) if (!index.has(c)) report(`Missing column "${c}".`);
  if (bad) return null;

  const rows: Row[] = [];
  for (const rec of data) {
    if (rec.cells.slice(names.length).some((c) => c.value.trim() !== "")) {
      problems.push({
        line: rec.line,
        message: 'Too many values. Put quotes around a value with a comma, like "1,250.50".',
      });
      continue;
    }
    rows.push({ line: rec.line, get: (c) => rec.cells[index.get(c) as number]?.value ?? "" });
  }
  return rows;
}

/**
 * A number of 0 or more, or null. "1,250.50" is accepted; a decimal comma is
 * not. In a semicolon file "12,500" may well mean twelve and a half, so a
 * thousands comma there needs the decimal point too.
 */
export function parseAmount(raw: string, delimiter: Delimiter): number | null {
  const s = raw.trim();
  if (/^(\d+(\.\d*)?|\.\d+)$/.test(s)) return Number(s);
  const grouped = delimiter === ";" ? /^\d{1,3}(,\d{3})+\.\d+$/ : /^\d{1,3}(,\d{3})+(\.\d+)?$/;
  return grouped.test(s) ? Number(s.replace(/,/g, "")) : null;
}

/** A number as this module reads it back: never in exponent form. */
export function writeAmount(n: number): string {
  const s = String(n);
  return s.includes("e") ? n.toFixed(20).replace(/\.?0+$/, "") : s;
}
