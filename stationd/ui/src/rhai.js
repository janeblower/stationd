// Rhai keywords and the literals that read like them.
const KEYWORDS = new Set(
  "let const fn if else switch while loop for in do until return throw try catch break continue import export as private this true false global".split(" "),
);

// Comments, strings (an unclosed one runs to the end, as the user is still typing it), numbers,
// function names before a call, other words.
const TOKEN =
  /(\/\/[^\n]*|\/\*[\s\S]*?(?:\*\/|$))|("(?:[^"\\\n]|\\.)*"?|`(?:[^`\\]|\\.)*`?|'(?:[^'\\\n]|\\.)')|(\b\d[\d_]*(?:\.\d+)?(?:e[+-]?\d+)?\b)|([A-Za-z_]\w*)(?=\s*\()|([A-Za-z_]\w*)/g;

const escape = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const span = (cls, s) => `<span class="${cls}">${escape(s)}</span>`;

/** Rhai source as escaped HTML with token spans, for a highlight layer under a textarea. */
export function highlight(src) {
  let out = "";
  let last = 0;
  for (const m of src.matchAll(TOKEN)) {
    out += escape(src.slice(last, m.index));
    const [all, comment, string, number, call, word] = m;
    if (comment) out += span("t-c", comment);
    else if (string) out += span("t-s", string);
    else if (number) out += span("t-n", number);
    else if (call) out += span(KEYWORDS.has(call) ? "t-k" : "t-f", call);
    else if (KEYWORDS.has(word)) out += span("t-k", word);
    else out += escape(all);
    last = m.index + all.length;
  }
  // A trailing newline needs a character after it, or the layer ends a line short of the textarea.
  return out + escape(src.slice(last)) + "\n ";
}
