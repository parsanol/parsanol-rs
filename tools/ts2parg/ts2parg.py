#!/usr/bin/env python3
"""tree-sitter grammar.json -> PARG (rs#1232).

Converts a tree-sitter grammar (grammar.json, optionally node-types.json) into a
PARG edition-2 grammar source that compiles with the `parsanol parg compile`
compiler.  Supported constructs are listed in README.md and `ts2parg
constructs`; anything else fails loudly by construct name.

Subcommands: lower, compile, census, constructs.
"""
from __future__ import annotations
import json, os, re, sys, unicodedata
from collections import defaultdict
from typing import Optional


class Unsupported(Exception):
    def __init__(self, name, detail=""):
        super().__init__(f"{name}: {detail}" if detail else name)
        self.name = name
        self.detail = detail


# ===========================================================================
# regex (Rust regex-syntax subset) -> regex AST
#   ('lit', ch, ci) | ('class', ranges, ci) | ('named', name, neg) |
#   ('cat', code, neg) | ('prop', name, neg) | ('seq', [...]) | ('alt', [...]) |
#   ('rep', node, lo, hi, greedy) | ('empty',)
# ===========================================================================

class RegexParser:
    def __init__(self, text):
        self.s = text
        self.i = 0

    def peek(self):
        return self.s[self.i] if self.i < len(self.s) else None

    def parse(self):
        node = self.parse_alt(False, False)
        if self.i != len(self.s):
            raise Unsupported("regex_parse", f"unexpected {self.s[self.i:self.i+10]!r}")
        return node

    def parse_alt(self, ci, dotall):
        branches = [self.parse_concat(ci, dotall)]
        while self.peek() == '|':
            self.i += 1
            branches.append(self.parse_concat(ci, dotall))
        return branches[0] if len(branches) == 1 else ('alt', branches)

    def parse_concat(self, ci, dotall):
        items = []
        while self.i < len(self.s) and self.peek() not in '|)':
            items.append(self.parse_repeat(ci, dotall))
        if not items:
            return ('empty',)
        return items[0] if len(items) == 1 else ('seq', items)

    def parse_repeat(self, ci, dotall):
        atom = self.parse_atom(ci, dotall)
        while self.i < len(self.s):
            c = self.peek()
            if c == '*':
                self.i += 1; lo, hi = 0, None
            elif c == '+':
                self.i += 1; lo, hi = 1, None
            elif c == '?':
                self.i += 1; lo, hi = 0, 1
            elif c == '{':
                m = re.compile(r"\{(\d+)(?:,(\d*))?\}").match(self.s, self.i)
                if not m:
                    raise Unsupported("regex_parse", f"bad repetition {self.s[self.i:self.i+12]!r}")
                self.i = m.end()
                lo = int(m.group(1))
                if m.group(2) is None:
                    hi = lo
                elif m.group(2) == "":
                    hi = None
                else:
                    hi = int(m.group(2))
            else:
                break
            greedy = True
            if self.peek() == '?':
                self.i += 1
                greedy = False
            atom = ('rep', atom, lo, hi, greedy)
        return atom

    def parse_atom(self, ci, dotall):
        c = self.peek()
        if c is None:
            raise Unsupported("regex_parse", "unexpected end")
        if c == '(':
            self.i += 1
            if self.peek() == '?':
                self.i += 1
                c2 = self.peek()
                if c2 == ':':
                    self.i += 1
                    inner = self.parse_alt(ci, dotall)
                    self.expect(')')
                    return inner
                if c2 == 'P' and self.s[self.i+1:self.i+2] == '<':
                    self.i += 2
                    while self.peek() not in (None, '>'):
                        self.i += 1
                    self.expect('>')
                    inner = self.parse_alt(ci, dotall)
                    self.expect(')')
                    return inner
                if c2 == '<' and self.s[self.i+1:self.i+2] not in ('=', '!'):
                    self.i += 1
                    while self.peek() not in (None, '>'):
                        self.i += 1
                    self.expect('>')
                    inner = self.parse_alt(ci, dotall)
                    self.expect(')')
                    return inner
                if c2 in ('=', '!'):
                    raise Unsupported("regex_lookaround", f"(?{c2}")
                j = self.i
                while self.i < len(self.s) and self.s[self.i] not in ':)-':
                    self.i += 1
                flags = self.s[j:self.i]
                if self.peek() == ')':
                    # inline flag set applies to the rest of the enclosing group:
                    # the tree-sitter grammars that use (?i) put it at pattern top
                    # level; the caller catches that via regex_top_flags.
                    raise Unsupported("regex_inline_flags", f"(?{flags})")
                if self.peek() == ':':
                    self.i += 1
                    nci, ndot = self.apply_flags(flags, ci, dotall)
                    inner = self.parse_alt(nci, ndot)
                    self.expect(')')
                    return inner
                raise Unsupported("regex_parse", f"bad group (?{flags}")
            inner = self.parse_alt(ci, dotall)
            self.expect(')')
            return inner
        if c == '[':
            return self.parse_class(ci)
        if c == '.':
            self.i += 1
            if dotall:
                return ('class', [(0, 0x10FFFF)], False)
            return ('class', [(0, 0x09), (0x0B, 0x10FFFF)], False)
        if c == '\\':
            return self.parse_escape(ci)
        self.i += 1
        return ('lit', c, ci)

    def apply_flags(self, flags, ci, dotall):
        neg = False
        nci, ndot = ci, dotall
        for f in flags:
            if f == '-':
                neg = True; continue
            if f == 'i':
                nci = not neg
            elif f == 's':
                ndot = not neg
            elif f == 'u':
                pass
            elif f in ('x', 'U', 'R', 'm'):
                raise Unsupported("regex_flag", f"(?{f})")
            else:
                raise Unsupported("regex_flag", f"?{f}")
        return nci, ndot

    def expect(self, ch):
        if self.peek() != ch:
            raise Unsupported("regex_parse", f"expected {ch!r} at {self.s[self.i:self.i+10]!r}")
        self.i += 1

    def parse_escape(self, ci):
        self.i += 1
        c = self.peek()
        if c is None:
            raise Unsupported("regex_parse", "trailing backslash")
        self.i += 1
        simple = {'n': '\n', 'r': '\r', 't': '\t', 'f': '\f', 'v': '\v', 'a': '\a', '0': '\0'}
        if c in simple:
            return ('lit', simple[c], ci)
        if c == 'x':
            return ('lit', self.read_hex(2), ci)
        if c == 'u':
            return ('lit', self.read_hex(4), ci)
        if c == 'U':
            return ('lit', self.read_hex(8), ci)
        if c == 'd':
            return ('named', 'digit', False)
        if c == 'D':
            return ('named', 'digit', True)
        if c == 's':
            return ('named', 'space', False)
        if c == 'S':
            return ('named', 'space', True)
        if c == 'w':
            return ('named', 'word', False)
        if c == 'W':
            return ('named', 'word', True)
        if c == 'b' or c == 'B':
            raise Unsupported("regex_word_boundary", "\\b/\\B")
        if c in ('p', 'P'):
            neg = c == 'P'
            if self.peek() == '{':
                self.i += 1
                j = self.i
                while self.peek() not in (None, '}'):
                    self.i += 1
                name = self.s[j:self.i]
                self.expect('}')
            else:
                name = self.peek(); self.i += 1
            return classify_property(name, neg)
        return ('lit', c, ci)

    def read_hex(self, n):
        if self.peek() == '{':
            self.i += 1
            j = self.i
            while self.peek() not in (None, '}'):
                self.i += 1
            v = int(self.s[j:self.i], 16)
            self.expect('}')
            return chr(v)
        j = self.i
        self.i += n
        try:
            return chr(int(self.s[j:j+n], 16))
        except ValueError:
            raise Unsupported("regex_parse", f"bad hex escape {self.s[j-2:j+n]!r}")

    def parse_class(self, ci):
        self.i += 1
        neg = False
        if self.peek() == '^':
            neg = True; self.i += 1
        ranges = []
        first = True
        while self.i < len(self.s):
            c = self.peek()
            if c == ']' and not first:
                self.i += 1
                break
            first = False
            if c == '\\':
                if self.i + 1 < len(self.s) and self.s[self.i+1] in ('d', 'D', 's', 'S', 'w', 'W', 'p', 'P'):
                    node = self.parse_escape(ci)
                    ranges.extend(atom_ranges(node))
                    continue
                ch = self.class_char(ci)
            elif c == '[' and self.s[self.i:self.i+2] == '[:':
                m = re.compile(r"\[:(\^?[a-z]+):\]").match(self.s, self.i)
                if not m:
                    raise Unsupported("regex_posix_class", self.s[self.i:self.i+12])
                ranges.extend(posix_ranges(m.group(1)))
                self.i = m.end()
                continue
            elif (not first or ranges) and c in ('&', '-', '~') and self.s[self.i:self.i+2] in ('&&', '--', '~~') and self.s[self.i+2:self.i+3] != ']':
                raise Unsupported("regex_class_set_op", self.s[self.i:self.i+6])
            else:
                ch = self.class_char(ci)
            if self.peek() == '-' and self.i + 1 < len(self.s) and self.s[self.i+1] != ']':
                self.i += 1
                c2 = self.s[self.i:self.i+2]
                if c2 in ('[:', '&&', '--', '~~'):
                    raise Unsupported("regex_class_set_op", "nested class")
                if c2[0] == '\\' and c2[1:2] in ('d','D','s','S','w','W','p','P'):
                    raise Unsupported("regex_class_set_op", "range to escape class")
                ch2 = self.class_char(ci)
                if ord(ch2) < ord(ch):
                    raise Unsupported("regex_parse", "reversed range")
                ranges.append((ord(ch), ord(ch2)))
            else:
                ranges.append((ord(ch), ord(ch)))
        else:
            raise Unsupported("regex_parse", "unterminated class")
        ranges = normalize(ranges)
        if ci:
            ranges = fold_ranges(ranges)
        if neg:
            ranges = complement(ranges)
        return ('class', ranges, False)

    def class_char(self, ci):
        c = self.peek()
        if c == '\\':
            self.i += 1
            e = self.peek()
            self.i += 1
            simple = {'n': '\n', 'r': '\r', 't': '\t', 'f': '\f', 'v': '\v', 'a': '\a', '0': '\0'}
            if e in simple:
                return simple[e]
            if e == 'x':
                return self.read_hex(2)
            if e == 'u':
                return self.read_hex(4)
            if e == 'U':
                return self.read_hex(8)
            return e
        self.i += 1
        return c


def normalize(ranges):
    rs = sorted(ranges)
    out = []
    for lo, hi in rs:
        if out and lo <= out[-1][1] + 1:
            out[-1] = (out[-1][0], max(out[-1][1], hi))
        else:
            out.append((lo, hi))
    return out


def complement(ranges):
    out = []
    cur = 0
    for lo, hi in normalize(ranges):
        if lo > cur:
            out.append((cur, lo - 1))
        cur = max(cur, hi + 1)
    if cur <= 0x10FFFF:
        out.append((cur, 0x10FFFF))
    return normalize([(lo, min(hi, 0xD7FF)) for lo, hi in out if lo <= 0xD7FF] +
                     [(max(lo, 0xE000), hi) for lo, hi in out if hi >= 0xE000])


_CAT_CACHE = None

def _build_cat_cache():
    global _CAT_CACHE
    if _CAT_CACHE is not None:
        return
    d = {}
    for cp in range(0x110000):
        if 0xD800 <= cp <= 0xDFFF:
            continue
        d.setdefault(unicodedata.category(chr(cp)), []).append(cp)
    for k, cps in d.items():
        rs = []
        for cp in cps:
            if rs and cp == rs[-1][1] + 1:
                rs[-1] = (rs[-1][0], cp)
            else:
                rs.append((cp, cp))
        d[k] = rs
    _CAT_CACHE = d


def category_ranges(cat):
    _build_cat_cache()
    if len(cat) == 1:
        out = []
        for k, v in _CAT_CACHE.items():
            if k.startswith(cat):
                out.extend(v)
        return normalize(out)
    return _CAT_CACHE.get(cat, [])


_PROPS = {
    'Alphabetic': None, 'White_Space': [(0x09, 0x0D), (0x20, 0x20), (0x85, 0x85), (0xA0, 0xA0), (0x1680, 0x1680), (0x2000, 0x200A), (0x2028, 0x2029), (0x202F, 0x202F), (0x205F, 0x205F), (0x3000, 0x3000)],
    'Control': None, 'Lowercase': None, 'Uppercase': None, 'Number': None,
}

def classify_property(name, neg):
    cat_names = set()
    _build_cat_cache()
    cat_names = set(_CAT_CACHE.keys())
    if name in cat_names:
        return ('cat', name, neg)
    if name in ('L', 'M', 'N', 'P', 'S', 'Z', 'C'):
        return ('cat', name, neg)
    if name in ('Alphabetic',):
        return ('named', 'alpha', neg)
    if name in ('White_Space',):
        return ('named', 'space', neg)
    if name in ('XID_Start', 'XID_Continue', 'ID_Start', 'ID_Continue'):
        return ('prop', name, neg)
    if name == 'Control':
        return ('cat', 'Cc', neg)
    if name == 'Number':
        return ('cat', 'N', neg)
    raise Unsupported("regex_property", f"\\p{{{name}}}")


def fold_ranges(ranges):
    out = list(ranges)
    for lo, hi in ranges:
        if hi - lo > 2000:
            continue
        for cp in range(lo, hi + 1):
            ch = chr(cp)
            for v in (ch.lower(), ch.upper(), ch.casefold()):
                if len(v) == 1 and v != ch:
                    out.append((ord(v), ord(v)))
    return out


_PROP_RANGE_CACHE = {}

def property_ranges(name):
    """Code-point ranges for a binary property (XID_Start etc.)."""
    if name in _PROP_RANGE_CACHE:
        return _PROP_RANGE_CACHE[name]
    if name in ('XID_Start', 'ID_Start'):
        cps = [cp for cp in range(0x110000) if not (0xD800 <= cp <= 0xDFFF) and chr(cp).isidentifier()]
    elif name in ('XID_Continue', 'ID_Continue'):
        cps = [cp for cp in range(0x110000) if not (0xD800 <= cp <= 0xDFFF) and ('a' + chr(cp)).isidentifier()]
    else:
        raise Unsupported("regex_property", name)
    rs = []
    for cp in cps:
        if rs and cp == rs[-1][1] + 1:
            rs[-1] = (rs[-1][0], cp)
        else:
            rs.append((cp, cp))
    _PROP_RANGE_CACHE[name] = rs
    return rs


def named_ranges(name):
    if name == 'digit':
        return category_ranges('Nd')
    if name == 'space':
        return _PROPS['White_Space']
    if name == 'word':
        return normalize(category_ranges('L') + category_ranges('Nl') + category_ranges('M') + category_ranges('Nd') +
                         category_ranges('Pc') + [(0x200C, 0x200D)] + category_ranges('Other_Alphabetic') if False else [])
    if name == 'alpha':
        return category_ranges('L')  # approximation; emitted as %c{alpha} so never used
    raise Unsupported("regex_named_class", name)


def atom_ranges(node):
    k = node[0]
    if k == 'class':
        return node[1]
    if k == 'named':
        name, neg = node[1], node[2]
        rs = named_ranges(name)
        return complement(rs) if neg else rs
    if k == 'cat':
        rs = category_ranges(node[1])
        return complement(rs) if node[2] else rs
    if k == 'prop':
        rs = property_ranges(node[1])
        return complement(rs) if node[2] else rs
    if k == 'lit':
        return [(ord(node[1]), ord(node[1]))]
    if k == 'seq':
        # only single chars: concatenation of single-char atoms -> not a class
        raise Unsupported("regex_class_set_op", "multi-char in class")
    raise Unsupported("regex_class_set_op", k)


def posix_ranges(name):
    raise Unsupported("regex_posix_class", name)


# ===========================================================================
# PARG AST
#   ('pstr', text, fold) ('pcls', ranges, fold) ('pnamed', name) ('pcat', code, neg)
#   ('pref', name) ('pseq', [..]) ('palt', [..]) ('prep', node, lo, hi, greedy)
#   ('peps',) ('peof',) ('plook', node)
# ===========================================================================

ANY_EXPR = "( %x00-D7FF / %xE000-10FFFF )"
EPS_EXPR = "[ ( !( %x00-D7FF / %xE000-10FFFF ) ( %x00-D7FF / %xE000-10FFFF ) ) ]"
EOF_EXPR = "!( %x00-D7FF / %xE000-10FFFF )"


def parg_string(text, fold=False):
    out = []
    for ch in text:
        o = ord(ch)
        if ch == '"':
            out.append('\\"')
        elif ch == '\\':
            out.append('\\\\')
        elif ch == '\n':
            out.append('\\n')
        elif ch == '\r':
            out.append('\\r')
        elif ch == '\t':
            out.append('\\t')
        elif 0x20 <= o < 0x7F or o >= 0xA0:
            out.append(ch)
        else:
            raise ValueError("control character %r must be lowered as a class atom" % ch)
    s = "".join(out)
    return ('%%i"%s"' if fold else '"%s"') % s


def lit_ast(text, fold=False):
    """A string literal as a PARG AST: one literal when every character is a
    string-safe character, otherwise literal runs interleaved with %x class
    atoms for control characters (PARG string literals cannot carry them)."""
    parts = []
    buf = []

    def flush():
        if buf:
            parts.append(('pstr', ''.join(buf), fold))
            del buf[:]

    for ch in text:
        o = ord(ch)
        if ch in '\n\r\t' or 0x20 <= o < 0x7F or o >= 0xA0:
            buf.append(ch)
        else:
            flush()
            parts.append(('pcls', [(o, o)], fold))
    flush()
    if not parts:
        return ('peps',)
    return parts[0] if len(parts) == 1 else ('pseq', parts)


def emit_class(ranges, fold=False):
    if not ranges:
        return EPS_EXPR  # empty class: never matches
    parts = []
    def hx(v):
        return ("%02X" % v) if v <= 0xFF else ("%X" % v)
    for lo, hi in ranges:
        pre = "%i" if fold else ""
        if lo == hi:
            parts.append("%s%%x%s" % (pre, hx(lo)))
        else:
            parts.append("%s%%x%s-%s" % (pre, hx(lo), hx(hi)))
    if len(parts) == 1:
        return parts[0]
    return "( " + " / ".join(parts) + " )"


def emit_parg(node, ctx=0):
    """Emit PARG text. ctx: 0 = top / alt branch, 1 = seq item."""
    k = node[0]
    if k == 'pstr':
        return parg_string(node[1], node[2])
    if k == 'pcls':
        return emit_class(node[1], node[2])
    if k == 'pnamed':
        name = node[1]
        shorthand = {'digit': '\\d', 'space': '\\s', 'word': '\\w', 'alpha': '%c{alpha}'}
        if name in shorthand:
            return shorthand[name]
        return '%%c{%s}' % name
    if k == 'pcat':
        code, neg = node[1], node[2]
        if neg:
            return "( !( %%p{%s} ) %s )" % (code, ANY_EXPR)
        return '%%p{%s}' % code
    if k == 'pneg':
        return "( !( %s ) %s )" % (emit_parg(node[1], 0), ANY_EXPR)
    if k == 'pref':
        return node[1]
    if k == 'pcap':
        return "( %s ) as %s" % (emit_parg(node[1], 0), node[2])
    if k == 'peps':
        return EPS_EXPR
    if k == 'peof':
        return EOF_EXPR
    if k == 'plook':
        return "!( %s )" % emit_parg(node[1], 0)
    if k == 'pseq':
        parts = [emit_parg(c, 1) for c in node[1]]
        if not parts:
            return EPS_EXPR
        if len(parts) == 1:
            return parts[0]
        return " ".join(parts)
    if k == 'palt':
        branches = [emit_parg(b, 0) for b in node[1]]
        if len(branches) == 1:
            return branches[0]
        txt = " / ".join(branches)
        return "( %s )" % txt if ctx == 1 else txt
    if k == 'prep':
        child, lo, hi, greedy = node[1], node[2], node[3], node[4]
        body = emit_parg(child, 0)
        if lo == 0 and hi is None:
            return ("*?( %s )" if not greedy else "*( %s )") % body
        if lo == 1 and hi is None:
            return ("1*?( %s )" if not greedy else "1*( %s )") % body
        if lo == 0 and hi == 1:
            return ("[? %s ]" if not greedy else "[ %s ]") % body
        if hi is None:
            prefix = "%d*" % lo
        else:
            prefix = "%d*%d" % (lo, hi)
        return "%s%s( %s )" % (prefix, "?" if not greedy else "", body)
    raise Unsupported("emit_internal", k)


# ===========================================================================
# tree-sitter grammar lowering
# ===========================================================================

def parse_pattern_regex(pattern):
    """Parse a tree-sitter PATTERN into (regex AST, fold): a top-level (?i)
    flag prefix is stripped and returned as fold."""
    fold = False
    m = re.match(r'^((?:\(\?[a-z]+\))+)', pattern)
    if m:
        flags = m.group(1)
        for fm in re.finditer(r'\(\?([a-z]+)\)', flags):
            if 'i' in fm.group(1):
                fold = True
            if any(c in fm.group(1) for c in 'xU'):
                raise Unsupported("regex_flag", flags)
        pattern = pattern[m.end():]
    return RegexParser(pattern).parse(), fold


def rx_ends(rx, text, i, fold=False):
    """Set of end offsets after matching regex AST `rx` at text[i:]."""
    k = rx[0]
    if k == 'empty':
        return {i}
    if k == 'lit':
        if i >= len(text):
            return set()
        ci = fold or rx[2]
        a, b = text[i], rx[1]
        if a == b or (ci and a.lower() == b.lower()):
            return {i + 1}
        return set()
    if k == 'class':
        if i >= len(text):
            return set()
        cp = ord(text[i])
        return {i + 1} if any(lo <= cp <= hi for lo, hi in rx[1]) else set()
    if k in ('named', 'cat', 'prop'):
        if i >= len(text):
            return set()
        cp = ord(text[i])
        return {i + 1} if any(lo <= cp <= hi for lo, hi in atom_ranges(rx)) else set()
    if k == 'seq':
        cur = {i}
        for part in rx[1]:
            nxt = set()
            for pos in cur:
                nxt |= rx_ends(part, text, pos, fold)
            cur = nxt
            if not cur:
                return set()
        return cur
    if k == 'alt':
        out = set()
        for part in rx[1]:
            out |= rx_ends(part, text, i, fold)
        return out
    if k == 'rep':
        child, lo, hi, greedy = rx[1], rx[2], rx[3], rx[4]
        out = set()
        frontier = {i}
        count = 0
        if lo == 0:
            out.add(i)
        while frontier and (hi is None or count < hi):
            nxt = set()
            for pos in frontier:
                for e in rx_ends(child, text, pos, fold):
                    if e != pos or count + 1 <= lo:
                        nxt.add(e)
            count += 1
            if count >= lo:
                out |= nxt
            frontier = nxt
            if not frontier:
                break
        return out
    return set()


def rx_fullmatch(rx, text, fold=False):
    return len(text) in rx_ends(rx, text, 0, fold)


PARG_SECTION_KEYWORDS = {'entry', 'test', 'bindings', 'preprocess', 'resync', 'glue',
                         'state', 'tokens', 'render', 'derive', 'import', 'skip', 'atomic'}


class Lowerer:
    def __init__(self, grammar, node_types=None, shape_captures=False):
        self.shape_captures = shape_captures
        self._scc_members = set()
        self._cap_counter = 0
        self.g = grammar
        self.name = grammar.get('name', 'grammar')
        self.rules = grammar['rules']
        self.extras = grammar.get('extras', [])
        self.word = grammar.get('word')
        self.reserved = grammar.get('reserved') or {}
        self.supertypes = set(grammar.get('supertypes', []))
        self.inline = set(grammar.get('inline', []))
        self.precedences = grammar.get('precedences') or []
        self.conflicts = grammar.get('conflicts') or []
        self.node_types = node_types
        self.unsupported = []          # list of (construct, detail)
        self.warnings = []
        self.aux_rules = []            # extra emitted rules (name, text)
        self.aux_count = 0
        self.renames = {}
        self.rule_kind = {}            # name -> 'token' | 'parser'
        self.extra_rules = set()       # rules referenced by extras (trivia)
        self.keywords = set()
        self._first_cache = {}
        self._desc_cache = {}
        self._lead_cache = {}
        self._firstr_cache = {}
        _EXTENDS_CACHE.clear()
        _DISJOINT_CACHE.clear()

    # -- naming ------------------------------------------------------------
    def plan_names(self):
        existing = set(self.rules)
        for name in self.rules:
            if not re.match(r'^[A-Za-z_][A-Za-z0-9_]*$', name):
                new = re.sub(r'[^A-Za-z0-9_]', '_', name)
                if not re.match(r'^[A-Za-z_]', new):
                    new = "_" + new
                while new in existing or new in self.renames.values():
                    new = "_" + new
                self.renames[name] = new
                existing.add(new)
                continue
            if name in PARG_SECTION_KEYWORDS:
                new = "ts_" + name
                while new in existing:
                    new = "_" + new
                self.renames[name] = new
                existing.add(new)

    def ref(self, name):
        if name not in self.rules:
            raise Unsupported("unknown_rule_reference", name)
        return self.renames.get(name, name)

    # -- classification ----------------------------------------------------
    @staticmethod
    def strip_wrappers(node):
        while node.get('type') in ('PREC', 'PREC_LEFT', 'PREC_RIGHT', 'PREC_DYNAMIC', 'FIELD', 'ALIAS'):
            node = node['content']
        return node

    def classify(self):
        for name, body in self.rules.items():
            t = self.strip_wrappers(body).get('type')
            if t in ('STRING', 'PATTERN', 'TOKEN', 'IMMEDIATE_TOKEN', 'EOF'):
                self.rule_kind[name] = 'token'
            else:
                self.rule_kind[name] = 'parser'
        # rules referenced from extras are lexical (separator) rules
        pending = [e['name'] for e in self.extras if e.get('type') == 'SYMBOL']
        seen = set()
        while pending:
            name = pending.pop()
            if name in seen or name not in self.rules:
                continue
            seen.add(name)
            self.extra_rules.add(name)
            if self.rule_kind.get(name) == 'parser':
                self.rule_kind[name] = 'token'
            def refs(n, out):
                if isinstance(n, dict):
                    if n.get('type') == 'SYMBOL' and n.get('name') in self.rules:
                        out.append(n['name'])
                    for v in n.values():
                        refs(v, out)
                elif isinstance(n, list):
                    for v in n:
                        refs(v, out)
            sub = []
            refs(self.rules.get(name, {}), sub)
            pending.extend(sub)

    # -- keyword analysis --------------------------------------------------
    def plan_keywords(self):
        if not self.word:
            return
        word = self.word
        try:
            wbody = self.strip_wrappers(self.rules[word])
            if wbody.get('type') == 'PATTERN':
                wpat = wbody['value']
            elif wbody.get('type') == 'TOKEN' or wbody.get('type') == 'IMMEDIATE_TOKEN':
                wpat = self.strip_wrappers(wbody['content']).get('value')
            else:
                self.warnings.append(("word_pattern_is_complex", word))
                return
            wrx, wfold = parse_pattern_regex(wpat)
        except Exception as ex:
            self.warnings.append(("word_pattern_uncompilable", str(ex)))
            return
        # collect keyword candidates: string literal tokens (from all STRING nodes
        # used as tokens or as inline literals in parser rules)
        cands = set()
        def visit(node):
            if isinstance(node, dict):
                t = node.get('type')
                if t == 'STRING':
                    cands.add(node['value'])
                for v in node.values():
                    visit(v)
            elif isinstance(node, list):
                for v in node:
                    visit(v)
        visit(self.rules)
        kws = set()
        for text in cands:
            if text and all((ch.isalpha() or ch == '_') for ch in text) and rx_fullmatch(wrx, text, wfold):
                kws.add(text)
        self.keywords = kws

    def reserved_keywords(self):
        """reserved.global list, as literal strings that are keywords."""
        out = set()
        if self.reserved:
            first = next(iter(self.reserved.values()), None)
            for item in first or []:
                if isinstance(item, dict) and item.get('type') == 'STRING':
                    if item['value'] in self.keywords:
                        out.add(item['value'])
                elif isinstance(item, dict) and item.get('type') == 'SYMBOL':
                    nm = item['name']
                    b = self.strip_wrappers(self.rules.get(nm, {}))
                    if b.get('type') == 'STRING' and b['value'] in self.keywords:
                        out.add(b['value'])
        return out

    # -- regex lowering ----------------------------------------------------
    def regex_ast(self, pattern):
        # top-level (?i) prefix appears in some patterns: strip and apply fold
        fold = False
        m = re.match(r'^(\(\?([a-z]+)\))+', pattern)
        if m:
            flags = m.group(0)
            for fm in re.finditer(r'\(\?([a-z]+)\)', flags):
                if 'i' in fm.group(1):
                    fold = True
                if any(c in fm.group(1) for c in 'xU'):
                    raise Unsupported("regex_flag", flags)
            pattern = pattern[m.end():]
        rx = RegexParser(pattern).parse()
        ast = self.regex_to_ast(rx, fold)
        return ast

    def regex_to_ast(self, rx, fold=False):
        k = rx[0]
        if k == 'empty':
            return ('peps',)
        if k == 'lit':
            return lit_ast(rx[1], fold or rx[2])
        if k == 'class':
            ranges = rx[1]
            # fold was applied in the parser when ci; rx[2] marks class fold
            if fold:
                ranges = fold_ranges(ranges)
            return self.class_or_named(ranges)
        if k == 'named':
            name, neg = rx[1], rx[2]
            if not neg:
                if name in ('digit', 'space', 'word'):
                    return ('pnamed', name)
                if name == 'alpha':
                    return ('pnamed', 'alpha')
            return self.class_or_named(atom_ranges(rx))
        if k == 'cat':
            return ('pcat', rx[1], rx[2])
        if k == 'prop':
            rs = atom_ranges(rx)
            return self.class_or_named(rs)
        if k == 'seq':
            items = []
            run = []
            run_fold = None
            for c in rx[1]:
                if c[0] == 'lit':
                    f = fold or c[2]
                    if run and f != run_fold:
                        items.append(lit_ast(''.join(run), run_fold))
                        run = []
                    run.append(c[1])
                    run_fold = f
                else:
                    if run:
                        items.append(lit_ast(''.join(run), run_fold))
                        run = []
                    items.append(self.regex_to_ast(c, fold))
            if run:
                items.append(lit_ast(''.join(run), run_fold))
            return flatten_seq(items)
        if k == 'alt':
            branches = [self.regex_to_ast(c, fold) for c in rx[1]]
            return ('palt', branches)
        if k == 'rep':
            child = self.regex_to_ast(rx[1], fold)
            return ('prep', child, rx[2], rx[3], rx[4])
        raise Unsupported("regex_lower", k)

    def class_or_named(self, ranges):
        ranges = normalize(ranges)
        # recognize common named classes for compactness
        if ranges == named_ranges('digit'):
            return ('pnamed', 'digit')
        if ranges == _PROPS['White_Space']:
            return ('pnamed', 'space')
        return ('pcls', ranges, False)

    # -- trivia ------------------------------------------------------------
    def lower_extra(self, e):
        t = e.get('type')
        if t == 'PATTERN':
            return self.regex_ast(e['value'])
        if t == 'STRING':
            return lit_ast(e['value'], False)
        if t == 'SYMBOL':
            name = e['name']
            if self.rule_kind.get(name) != 'token':
                raise Unsupported("extra_references_parser_rule", name)
            return ('pref', self.ref(name))
        if t in ('TOKEN', 'IMMEDIATE_TOKEN'):
            return self.regex_to_ast(RegexParser(self.strip_wrappers(e['content']).get('value', '')).parse())
        raise Unsupported("extra_node", t)

    def emit_trivia(self):
        if not self.extras:
            return []
        branches = []
        for e in self.extras:
            branches.append(self.lower_extra(e))
        alt = branches[0] if len(branches) == 1 else ('palt', branches)
        return ["  trivia = %s" % emit_parg(alt, 0)]

    # -- expression lowering ------------------------------------------------
    def _capture(self, node, base):
        """Wrap a node in a capture with a globally unique name.

        PARG rejects two captures of the same name in one sequence, so the
        shape profile suffixes each capture with a running number; the
        comparison strips the suffix again (see shape_sequence).
        """
        self._cap_counter += 1
        return ('pcap', node, "%s__%d" % (base, self._cap_counter))

    def lower_expr(self, node, ctx, rule_name):
        """ctx: 'parser' or 'token'. Returns PARG AST."""
        t = node.get('type')
        if t == 'STRING':
            text = node['value']
            if text == '':
                return ('peps',)
            if text == '\u0000':
                return ('peof',)
            if text in self.keywords:
                return ('pseq', [lit_ast(text, False), ('plook', ('pref', self.wordcont_name()))])
            return lit_ast(text, False)
        if t == 'PATTERN':
            return self.regex_ast(node['value'])
        if t == 'BLANK':
            return ('peps',)
        if t == 'SYMBOL':
            name = node['name']
            if name not in self.rules:
                raise Unsupported("unknown_rule_reference", name)
            if (self.shape_captures and ctx == 'parser'
                    and self.rule_kind.get(name) == 'token'
                    and name not in self.extra_rules):
                return self._capture(('pref', self.ref(name)), self.ref(name))
            return ('pref', self.ref(name))
        if t == 'SEQ':
            items = [self.lower_expr(m, ctx, rule_name) for m in node['members']]
            return flatten_seq(items)
        if t == 'CHOICE':
            branches = [self.lower_expr(m, ctx, rule_name) for m in node['members']]
            return flatten_alt(branches)
        if t == 'REPEAT':
            return ('prep', self.lower_expr(node['content'], ctx, rule_name), 0, None, True)
        if t == 'REPEAT1':
            return ('prep', self.lower_expr(node['content'], ctx, rule_name), 1, None, True)
        if t == 'FIELD':
            return self.lower_expr(node['content'], ctx, rule_name)
        if t == 'ALIAS':
            return self.lower_expr(node['content'], ctx, rule_name)
        if t in ('PREC', 'PREC_LEFT', 'PREC_RIGHT', 'PREC_DYNAMIC'):
            return self.lower_expr(node['content'], ctx, rule_name)
        if t == 'EOF':
            return ('peof',)
        if t == 'TOKEN' or t == 'IMMEDIATE_TOKEN':
            if ctx == 'token':
                return self.lower_expr(node['content'], 'token', rule_name)
            # synthesize an atomic helper rule
            self.aux_count += 1
            hname = "_ts_tok%d" % self.aux_count
            body = self.lower_expr(node['content'], 'token', hname)
            self.aux_rules.append((hname, body))
            if t == 'IMMEDIATE_TOKEN':
                self.__dict__.setdefault('_imm_helpers', set()).add(hname)
            return ('pref', hname)
        if t == 'RESERVED':
            raise Unsupported("reserved_word_context", node.get('context_name', ''))
        if t == 'EOF':
            return ('peof',)
        raise Unsupported("node_type", str(t))

    def wordcont_name(self):
        return "_ts_wordcont"

    # -- immediate tokens ---------------------------------------------------
    def compute_immediates(self, lowered):
        imm = set()
        for name in lowered:
            if self.rule_kind[name] == 'token':
                if self.strip_wrappers(self.rules[name]).get('type') == 'IMMEDIATE_TOKEN':
                    imm.add(name)
        imm |= self.__dict__.get('_imm_helpers', set())
        self._imm_tokens = imm
        self._starts_imm = {}
        changed = True
        while changed:
            changed = False
            for name, body in lowered.items():
                if name in self._starts_imm or self.rule_kind[name] == 'token':
                    continue
                if self.starts_immediate(body):
                    self._starts_imm[name] = True
                    changed = True

    def first_kinds(self, node):
        k = node[0]
        if k in ('pstr', 'pcls', 'pnamed', 'pcat', 'pneg'):
            return {'non'}
        if k in ('peof', 'peps', 'plook'):
            return set()
        if k == 'pref':
            name = node[1]
            if self.rule_kind.get(name) == 'token':
                return {'imm'} if name in self._imm_tokens else {'non'}
            return {'imm'} if self._starts_imm.get(name) else {'non'}
        if k == 'pseq':
            out = set()
            for c in node[1]:
                out |= self.first_kinds(c)
                if not self.nullable(c):
                    break
            return out
        if k == 'palt':
            out = set()
            for c in node[1]:
                out |= self.first_kinds(c)
            return out
        if k == 'prep':
            return self.first_kinds(node[1])
        return {'non'}

    def starts_immediate(self, node):
        kinds = self.first_kinds(node)
        return bool(kinds) and kinds == {'imm'}

    def is_immediate_ref(self, node):
        if node[0] != 'pref':
            return False
        name = node[1]
        if self.rule_kind.get(name) == 'token':
            return name in self._imm_tokens
        return bool(self._starts_imm.get(name))

    def trivia_refs(self):
        """Rules transitively referenced by the trivia definition (for glue)."""
        def refs_of(n, acc):
            if n[0] == 'pref': acc.add(n[1])
            elif n[0] in ('pseq', 'palt'):
                for c in n[1]: refs_of(c, acc)
            elif n[0] == 'prep': refs_of(n[1], acc)
            elif n[0] == 'plook': refs_of(n[1], acc)
        acc = set()
        if not self.extras:
            return acc
        branches = [self.lower_extra(e) for e in self.extras]
        alt = branches[0] if len(branches) == 1 else ('palt', branches)
        refs_of(alt, acc)
        pending = list(acc)
        seen = set()
        while pending:
            r = pending.pop()
            if r in seen: continue
            seen.add(r)
            body = self._lowered.get(r)
            if body is not None:
                sub = set(); refs_of(body, sub)
                acc |= sub
                pending.extend(sub)
        return acc

    # -- full lowering -----------------------------------------------------
    def lower(self):
        self.plan_names()
        if self.g.get('inherits'):
            raise Unsupported("grammar_inheritance", ", ".join(self.g['inherits']))
        if self.g.get('externals'):
            names = [e.get('name') if isinstance(e, dict) else str(e) for e in self.g['externals']]
            raise Unsupported("external_scanner", "%d external tokens: %s" % (
                len(names), ", ".join(n for n in names if n)[:200]))
        self.classify()
        self.plan_keywords()

        lowered = {}
        for name, body in self.rules.items():
            ctx = 'token' if self.rule_kind[name] == 'token' else 'parser'
            try:
                lowered[name] = self.lower_expr(body, ctx, name)
            except Unsupported as ex:
                self.unsupported.append((ex.name, "%s: %s" % (name, ex.detail)))

        if self.unsupported:
            raise Unsupported(self.unsupported[0][0], "; ".join("%s (%s)" % u for u in self.unsupported[:8]))

        if self.word and self.rule_kind.get(self.word) == 'token':
            rk = self.reserved_keywords()
            if rk:
                kwalt = alt_of([('pseq', [lit_ast(k, False), ('plook', ('pref', self.wordcont_name()))])
                                for k in sorted(rk, key=lambda x: (-len(x), x))])
                lowered[self.word] = ('pseq', [('plook', kwalt), lowered[self.word]])

        self.compute_nullable(lowered)
        self._scc_dropped = set()
        lowered = self.rewrite_left_recursion(lowered)
        self._lowered = lowered
        self.compute_immediates(lowered)
        if self.extras:
            for name in list(lowered):
                if self.rule_kind[name] == 'parser':
                    lowered[name] = self.add_trivia(lowered[name], name, True)
        self.compute_first_ranges(lowered)
        for name in list(lowered):
            lowered[name] = self.reorder_choices(lowered[name], lowered, set())
        if self.shape_captures:
            for name in list(lowered):
                if self.rule_kind[name] == 'parser' and name not in self._scc_members:
                    lowered[name] = self._capture(lowered[name], self.ref(name))

        lines = []
        lines.append("# Generated by tools/ts2parg from the tree-sitter grammar.json of %r." % self.name)
        lines.append("# Do not edit: re-run the converter.")
        gname = re.sub(r'[^A-Za-z0-9_]', '_', self.name) + "_ts"
        lines.append('grammar %s version "1.0.0" edition 2 {' % gname)
        if self.extras:
            glue = ['trivia'] + sorted(self.trivia_refs())
            lines.append("  glue " + " ".join(glue))
            lines.extend(self.emit_trivia())
        for name, body in lowered.items():
            if name in getattr(self, '_scc_dropped', set()):
                continue
            rn = self.renames.get(name, name)
            if self.rule_kind[name] == 'token':
                lines.append("  atomic %s = %s" % (rn, emit_parg(body, 0)))
            else:
                lines.append("  %s = %s" % (rn, emit_parg(body, 0)))
        for hname, body in self.aux_rules:
            lines.append("  atomic %s = %s" % (hname, emit_parg(body, 0)))
        if self.word and self.keywords:
            ranges = self.word_continuation_ranges()
            lines.append("  atomic %s = %s" % (self.wordcont_name(), emit_class(ranges)))
        first = next(iter(self.rules))
        root = self.ref(first)
        if self.extras:
            lead = "" if self._starts_imm.get(first) else "*?( trivia ) "
            lines.append("  _ts_main = %s%s *( trivia )" % (lead, root))
            lines.append("  entry main: _ts_main")
        else:
            lines.append("  entry main: %s" % root)
        lines.append("}")
        return "\n".join(lines) + "\n"

    # -- nullability / leftmost --------------------------------------------
    def compute_nullable(self, lowered):
        self._nullable_rules = {}
        changed = True
        while changed:
            changed = False
            for name, body in lowered.items():
                if name in self._nullable_rules:
                    continue
                if self.nullable(body):
                    self._nullable_rules[name] = True
                    changed = True

    def nullable(self, node):
        k = node[0]
        if k in ('pstr', 'pcls', 'pcat', 'pnamed', 'pneg', 'peof', 'plook'):
            return False
        if k == 'peps':
            return True
        if k == 'pcap':
            return self.nullable(node[1])
        if k == 'pref':
            return self._nullable_rules.get(node[1], False)
        if k == 'pseq':
            return all(self.nullable(c) for c in node[1])
        if k == 'palt':
            return any(self.nullable(c) for c in node[1])
        if k == 'prep':
            return node[2] == 0 or self.nullable(node[1])
        return False

    def leftmost_refs(self, node, out):
        k = node[0]
        if k == 'pcap':
            self.leftmost_refs(node[1], out)
            return out
        if k == 'pref':
            out.add(node[1])
        elif k == 'pseq':
            for c in node[1]:
                self.leftmost_refs(c, out)
                if not self.nullable(c):
                    break
        elif k == 'palt':
            for c in node[1]:
                self.leftmost_refs(c, out)
        elif k == 'prep':
            self.leftmost_refs(node[1], out)
        return out

    def left_sccs(self, lowered):
        """Strongly connected components of the leftmost-ref graph (parser rules)."""
        self._lowered = lowered
        names = [n for n in lowered if self.rule_kind[n] == 'parser']
        graph = {n: [r for r in self.leftmost_refs(lowered[n], set())
                     if self.rule_kind.get(r) == 'parser'] for n in names}
        index = {}
        low = {}
        stack = []
        onstack = set()
        sccs = []
        counter = [0]
        def strong(v):
            index[v] = low[v] = counter[0]; counter[0] += 1
            stack.append(v); onstack.add(v)
            for w in graph.get(v, []):
                if w not in index:
                    strong(w); low[v] = min(low[v], low[w])
                elif w in onstack:
                    low[v] = min(low[v], index[w])
            if low[v] == index[v]:
                comp = []
                while True:
                    w = stack.pop(); onstack.discard(w); comp.append(w)
                    if w == v: break
                if len(comp) > 1 or v in graph.get(v, []):
                    sccs.append(comp)
        for n in names:
            if n not in index:
                strong(n)
        out = []
        for comp in sccs:
            # keep declaration order
            out.append([n for n in names if n in set(comp)])
        return out

    def top_alts(self, node):
        if node[0] == 'palt':
            return list(node[1])
        return [node]

    def rewrite_left_recursion(self, lowered):
        """Collapse each left-recursive SCC into a single hub rule:
           hub = hub _suffix / _primary      (PARG's direct left-recursion form)
        where _primary are the non-SCC-headed alternatives and _suffix the
        remainders of the SCC-headed ones."""
        sccs = self.left_sccs(lowered)
        in_scc = {}
        for i, comp in enumerate(sccs):
            for m in comp:
                in_scc[m] = i
                self._scc_members.add(m)
        for i, comp in enumerate(sccs):
            members = set(comp)
            supers = [m for m in comp if m in self.supertypes]
            hub = supers[0] if supers else comp[0]
            primaries = []
            suffixes = []
            for R in comp:
                for b in self.top_alts(lowered[R]):
                    terms = list(b[1]) if b[0] == 'pseq' else [b]
                    for t in head_expand(terms):
                        if not t:
                            primaries.append(('peps',)); continue
                        head = t[0]
                        rest = t[1:]
                        if head[0] == 'pref' and head[1] in members:
                            if rest:
                                suffixes.append(make_seq(rest))
                        else:
                            primaries.append(make_seq([head] + rest))
            if not suffixes:
                raise Unsupported("left_recursion_cycle", hub)
            if not primaries:
                raise Unsupported("left_recursion_no_primary", hub)
            primary_ast = alt_of(primaries)
            suffix_ast = alt_of(suffixes)
            hub_body = ('palt', [('pseq', [('pref', hub), suffix_ast]), primary_ast])
            lowered[hub] = hub_body
            # other members: keep as an alias to the hub only when referenced
            others = [m for m in comp if m != hub]
            refs = self.refs_outside(lowered, members)
            for m in others:
                if m in refs:
                    # referenced from outside the SCC: point it at the hub
                    self.warnings.append(("left_recursion_member_alias", "%s -> %s" % (m, hub)))
                    lowered[m] = ('pref', hub)
                else:
                    lowered[m] = ('peps',)  # placeholder, dropped at emit
            self._scc_dropped = getattr(self, '_scc_dropped', set()) | set(
                m for m in others if m not in refs)
        return lowered

    def refs_outside(self, lowered, members):
        refs = set()
        def walk(node):
            if node[0] == 'pref':
                refs.add(node[1])
            elif node[0] in ('pseq', 'palt'):
                for ch in node[1]:
                    walk(ch)
            elif node[0] == 'prep':
                walk(node[1])
            elif node[0] == 'plook':
                walk(node[1])
        for rn, b in lowered.items():
            if rn in members:
                continue
            walk(b)
        return refs

    # -- choice reorder ------------------------------------------------------
    def tok_desc(self, node, lowered, seen):
        k = node[0]
        if k == 'pcap':
            return self.tok_desc(node[1], lowered, seen)
        if k == 'pstr':
            t = node[1]
            return _lit_desc(t)
        if k == 'pcls':
            return _cls_desc(node[1])
        if k in ('pnamed', 'pcat', 'pneg'):
            return _cls_desc(desc_ranges(node))
        if k in ('plook', 'peof'):
            return _lit_desc('')
        if k == 'pref':
            name = node[1]
            if name == 'trivia':
                return _lit_desc('')  # trivia is skipped by the prefix wrapper
            lowered = self._with_aux(lowered)
            if name not in lowered:
                return None
            if name in seen:
                # a recursive reference: described by its first-character set
                return {'lit': None, 'prefix': '', 'min': 1, 'max': None,
                        'first': self._firstr.get(name, []), 'parts': None}
            cache = self.__dict__.setdefault('_desc_cache', {})
            if name in cache:
                return cache[name]
            d = self.tok_desc(lowered[name], lowered, seen | {name})
            cache[name] = d
            return d
        if k == 'pseq':
            parts = [self.tok_desc(c, lowered, seen) for c in node[1]]
            if any(p is None for p in parts):
                return None
            return combine_desc(parts)
        if k == 'prep':
            c = self.tok_desc(node[1], lowered, seen)
            if c is None:
                return None
            lo, hi = node[2], node[3]
            mx = None if (hi is None or c['max'] is None) else hi * c['max']
            prefix = c['lit'] * lo if (c['lit'] is not None and lo > 0) else ''
            first = c['first'] if lo > 0 else []
            return {'lit': c['lit'] * lo if (c['lit'] is not None and lo == hi) else None,
                    'prefix': prefix, 'min': lo * c['min'], 'max': mx,
                    'first': normalize(first) if first else [], 'parts': None}
        if k == 'palt':
            parts = [self.tok_desc(c, lowered, seen) for c in node[1]]
            if any(p is None for p in parts):
                return None
            return combine_alt(parts)
        if k == 'peps':
            return _lit_desc('')
        return None

    def _with_aux(self, lowered):
        """lowered rules plus the synthesized token-helper rules."""
        aux = getattr(self, '_aux_map', None)
        if aux is None:
            aux = dict(self.aux_rules)
            self._aux_map = aux
        if not aux:
            return lowered
        merged = dict(aux)
        merged.update(lowered)
        return merged

    def compute_first_ranges(self, lowered):
        """Fixpoint first-character ranges per rule (approximates cyclic refs)."""
        lowered = self._with_aux(lowered)
        firsts = {name: [] for name in lowered}
        changed = True
        while changed:
            changed = False
            for name, body in lowered.items():
                r = self._first_ranges(body, firsts)
                if r != firsts[name]:
                    firsts[name] = r
                    changed = True
        self._firstr = firsts

    def _first_ranges(self, node, firsts):
        k = node[0]
        if k == 'pstr':
            t = node[1]
            return [(ord(t[0]), ord(t[0]))] if t else []
        if k == 'pcls':
            return node[1]
        if k in ('pnamed', 'pcat', 'pneg'):
            return desc_ranges(node)
        if k in ('peof', 'peps', 'plook'):
            return []
        if k == 'pcap':
            return self._first_ranges(node[1], firsts)
        if k == 'pref':
            return firsts.get(node[1], [])  # aux helpers are zero-width-free literals
        if k == 'pseq':
            out = []
            for c in node[1]:
                out.extend(self._first_ranges(c, firsts))
                if not self.nullable(c):
                    break
            return normalize(out) if out else []
        if k == 'palt':
            out = []
            for c in node[1]:
                out.extend(self._first_ranges(c, firsts))
            return normalize(out) if out else []
        if k == 'prep':
            return self._first_ranges(node[1], firsts)
        return []

    def leading_descs(self, node, lowered, seen, nullable_fn):
        """Descriptors of tokens that can start this node."""
        k = node[0]
        if k == 'pcap':
            return self.leading_descs(node[1], lowered, seen, nullable_fn)
        if k == 'pref':
            name = node[1]
            lowered = self._with_aux(lowered)
            cache = self.__dict__.setdefault('_lead_cache', {})
            if name in cache:
                return cache[name]
            if self.rule_kind.get(name) == 'token':
                d = self.tok_desc(node, lowered, set())
                out = [d] if d else []
                cache[name] = out
                return out
            if name in seen or name not in lowered:
                return []
            out = self.leading_descs(lowered[name], lowered, seen | {name}, nullable_fn)
            if len(out) > 48:
                out = out[:48]
            cache[name] = out
            return out
        if k in ('pstr', 'pcls', 'pnamed', 'pcat', 'pneg'):
            d = self.tok_desc(node, lowered, set())
            return [d] if d else []
        if k == 'pseq':
            out = []
            for c in node[1]:
                out.extend(self.leading_descs(c, lowered, seen, nullable_fn))
                if not self.nullable(c):
                    break
            return out
        if k == 'palt':
            out = []
            for c in node[1]:
                out.extend(self.leading_descs(c, lowered, seen, nullable_fn))
            return out
        if k == 'prep':
            return self.leading_descs(node[1], lowered, seen, nullable_fn)
        return []

    def token_seq(self, node):
        """Flattened token kinds of a branch: ('lit', c) ('imm', name)
        ('ref', name) ('cls', None) ('trivia', None)."""
        k = node[0]
        if k == 'pcap':
            return self.token_seq(node[1])
        if k == 'prep' and node[2] == 0 and node[1][0] == 'pref' and node[1][1] == 'trivia':
            return [('trivia', None)]
        if k == 'pseq':
            out = []
            for c in node[1]:
                out.extend(self.token_seq(c))
            return out
        if k == 'pstr':
            return [('lit', node[1])]
        if k == 'pref':
            if node[1] == 'trivia':
                return [('trivia', None)]
            return [('imm', node[1])] if self.is_immediate_ref(node) else [('ref', node[1])]
        if k == 'prep':
            return self.token_seq(node[1])
        if k in ('pcls', 'pnamed', 'pcat', 'pneg'):
            return [('cls', None)]
        if k == 'palt':
            return [('alt', None)]
        return [('other', None)]

    def reorder_choices(self, node, lowered, seen):
        k = node[0]
        if k == 'pseq':
            return ('pseq', [self.reorder_choices(c, lowered, seen) for c in node[1]])
        if k == 'prep':
            return ('prep', self.reorder_choices(node[1], lowered, seen), node[2], node[3], node[4])
        if k == 'plook':
            return ('plook', self.reorder_choices(node[1], lowered, seen))
        if k != 'palt':
            return node
        branches = [self.reorder_choices(b, lowered, seen) for b in node[1]]
        n = len(branches)
        full = [self.tok_desc(b, lowered, set()) for b in branches]
        if all(d is not None for d in full):
            lead = [[d] for d in full]
        else:
            lead = [self.leading_descs(b, lowered, seen, None) for b in branches]
        seqs = [self.token_seq(b) for b in branches]
        # constraint: j before i when some token in j extends one in i
        after = [set() for _ in range(n)]  # after[i] = indices that must come after i
        for i in range(n):
            for j in range(n):
                if i == j:
                    continue
                if any(extends(a, b) for a in lead[j] for b in lead[i]):
                    after[j].add(i)
                if prefers_immediate(seqs[i], seqs[j]):
                    after[i].add(j)
        if any(j in after[i] and i in after[j] for i in range(n) for j in range(n)):
            self.warnings.append(("choice_reorder_cycle", emit_parg(node, 0)[:120]))
            return ('palt', branches)
        order = []
        placed = set()
        changed = True
        while len(order) < n:
            # first unplaced index with no unplaced predecessor that must come before it
            pick = None
            for i in range(n):
                if i in placed:
                    continue
                preds = [j for j in range(n) if i in after[j] and j not in placed]
                if not preds:
                    pick = i
                    break
            if pick is None:
                pick = next(i for i in range(n) if i not in placed)
            order.append(pick)
            placed.add(pick)
        return ('palt', [branches[i] for i in order])

    # -- trivia prefix insertion -------------------------------------------
    def add_trivia(self, node, rule_name, head_is_self=False):
        T = ('prep', ('pref', 'trivia'), 0, None, False)  # *?( trivia ) lazy single-unit
        def wrap(child):
            return ('pseq', [T, child])
        k = node[0]
        if k in ('pstr', 'pcls', 'pnamed', 'pcat', 'pneg', 'peof'):
            return wrap(node)
        if k == 'pref':
            if head_is_self and node[1] == rule_name:
                return node
            return node if self.is_immediate_ref(node) else wrap(node)
        if k == 'pseq':
            out = []
            first = True
            for c in node[1]:
                if first and head_is_self and c[0] == 'pref' and c[1] == rule_name:
                    out.append(c)
                else:
                    out.append(self.add_trivia(c, rule_name))
                first = False
            return ('pseq', out)
        if k == 'palt':
            out = []
            for b in node[1]:
                is_self = head_is_self and ((b[0] == 'pref' and b[1] == rule_name) or
                                            (b[0] == 'pseq' and b[1] and b[1][0][0] == 'pref' and b[1][0][1] == rule_name))
                out.append(self.add_trivia(b, rule_name, is_self))
            return ('palt', out)
        if k == 'prep':
            return ('prep', self.add_trivia(node[1], rule_name), node[2], node[3], node[4])
        return node

    def word_continuation_ranges(self):
        wbody = self.strip_wrappers(self.rules[self.word])
        if wbody.get('type') == 'PATTERN':
            rx = RegexParser(wbody['value']).parse()
            return normalize(rx_alphabet(rx))
        if wbody.get('type') in ('TOKEN', 'IMMEDIATE_TOKEN'):
            inner = self.strip_wrappers(wbody['content'])
            if inner.get('type') == 'PATTERN':
                rx = RegexParser(inner['value']).parse()
                return normalize(rx_alphabet(rx))
        raise Unsupported("word_continuation", "complex word token")

    def legalize_left_recursion(self, name, lowered):
        return lowered[name]


def flatten_seq(items):
    out = []
    for it in items:
        if it[0] == 'pseq':
            out.extend(it[1])
        elif it[0] == 'peps':
            continue
        else:
            out.append(it)
    if not out:
        return ('peps',)
    if len(out) == 1:
        return out[0]
    return ('pseq', out)


def flatten_alt(branches):
    out = []
    has_eps = False
    for b in branches:
        if b[0] == 'palt':
            for bb in b[1]:
                if bb[0] == 'peps':
                    has_eps = True
                else:
                    out.append(bb)
        elif b[0] == 'peps':
            has_eps = True
        else:
            out.append(b)
    if has_eps:
        if not out:
            return ('peps',)
        inner = out[0] if len(out) == 1 else ('palt', out)
        return ('prep', inner, 0, 1, True)
    if len(out) == 1:
        return out[0]
    return ('palt', out)


def head_expand(terms):
    """Distribute a leading choice / optional so every alternative is a flat
    term list with a non-choice head."""
    if not terms:
        yield []
        return
    head, rest = terms[0], terms[1:]
    if head[0] == 'palt':
        for b in head[1]:
            sub = list(b[1]) if b[0] == 'pseq' else [b]
            yield from head_expand(sub + rest)
    elif head[0] == 'prep' and head[2] == 0:
        inner = head[1]
        sub = list(inner[1]) if inner[0] == 'pseq' else [inner]
        yield from head_expand(sub + rest)
        yield from head_expand(rest)
    elif head[0] == 'peps':
        yield from head_expand(rest)
    else:
        yield [head] + rest


def alt_of(nodes):
    if len(nodes) == 1:
        return nodes[0]
    return ('palt', nodes)


def make_seq(items):
    if not items:
        return ('peps',)
    return items[0] if len(items) == 1 else ('pseq', items)


def common_prefix(strs):
    if not strs:
        return ''
    pre = strs[0]
    for x in strs[1:]:
        i = 0
        while i < len(pre) and i < len(x) and pre[i] == x[i]:
            i += 1
        pre = pre[:i]
        if not pre:
            break
    return pre


def desc_ranges(node):
    k = node[0]
    if k == 'pcls':
        return node[1]
    if k == 'pcat':
        return category_ranges(node[1])
    if k == 'pnamed':
        if node[1] == 'digit':
            return category_ranges('Nd')
        if node[1] == 'space':
            return _PROPS['White_Space']
        return []
    return []


def prefers_immediate(a, b):
    """True when branch a and branch b share a token prefix and at the first
    difference a has a non-trivia token where b has leading trivia: the token
    match must be tried before the trivia-skip reading (the longest-match
    rule; e.g. a JSON string's content before its empty alternative)."""
    n = min(len(a), len(b))
    for idx in range(n):
        ta, tb = a[idx], b[idx]
        if ta == tb:
            continue
        if ta[0] == 'imm' and tb[0] == 'trivia':
            return True
        return False
    return False


def _lit_desc(t):
    return {'lit': t, 'prefix': t, 'min': len(t), 'max': len(t),
            'first': [(ord(c), ord(c)) for c in t[:1]] if t else [], 'parts': None}


def _cls_desc(ranges):
    return {'lit': None, 'prefix': '', 'min': 1, 'max': 1, 'first': ranges, 'parts': None}


def combine_desc(parts):
    parts = [p for p in parts if p is not None]
    if not parts:
        return _lit_desc('')
    prefix = ''
    all_lit = True
    for p in parts:
        if all_lit and p['lit'] is not None:
            prefix += p['lit']
        else:
            all_lit = False
            prefix += p['prefix']
            break
    mn = sum(p['min'] for p in parts)
    mx = 0
    for p in parts:
        if p['max'] is None:
            mx = None
            break
        mx += p['max']
    first = []
    for p in parts:
        first.extend(p['first'])
        if p['min'] > 0:
            break
    lit = prefix if all_lit else None
    return {'lit': lit, 'prefix': prefix, 'min': mn, 'max': mx,
            'first': normalize(first) if first else [], 'parts': parts}


def combine_alt(parts):
    parts = [p for p in parts if p is not None]
    if not parts:
        return None
    first = []
    for p in parts:
        first.extend(p['first'])
    mn = min(p['min'] for p in parts)
    mx = None if any(p['max'] is None for p in parts) else max(p['max'] for p in parts)
    prefix = common_prefix([p['prefix'] for p in parts])
    lit = common_prefix([p['lit'] for p in parts]) if all(p['lit'] is not None for p in parts) else None
    return {'lit': lit, 'prefix': prefix, 'min': mn, 'max': mx,
            'first': normalize(first) if first else [], 'parts': None}


def desc_after(d, n):
    """The descriptor of what may follow after consuming n leading literal chars."""
    if n <= 0 or d is None:
        return d
    if d.get('lit') is not None:
        return _lit_desc(d['lit'][n:])
    parts = d.get('parts')
    if not parts:
        return d
    rem = n
    out = []
    for p in parts:
        pl = p['prefix']
        if rem <= 0:
            out.append(p)
            continue
        if pl:
            take = min(rem, len(pl))
            rem -= take
            r = desc_after(p, take)
            if r is not None and not (r['lit'] == '' and r['max'] == 0):
                out.append(r)
        else:
            out.append(p)
    return combine_desc(out)


_DISJOINT_CACHE = {}


def _disjoint(f1, f2):
    """True when two sorted disjoint range lists share no code point."""
    if not f1 or not f2:
        return False
    key = (id(f1), id(f2))
    hit = _DISJOINT_CACHE.get(key)
    if hit is not None:
        return hit
    res = _disjoint_uncached(f1, f2)
    _DISJOINT_CACHE[key] = res
    _DISJOINT_CACHE[(id(f2), id(f1))] = res
    return res


def _disjoint_uncached(f1, f2):
    i = j = 0
    n1, n2 = len(f1), len(f2)
    while i < n1 and j < n2:
        lo1, hi1 = f1[i]
        lo2, hi2 = f2[j]
        if hi1 < lo2:
            i += 1
        elif hi2 < lo1:
            j += 1
        else:
            return False
    return True


_EXTENDS_CACHE = {}


def extends(a, b):
    """Can token `a` match a longer string at a position where `b` matches?"""
    if a is None or b is None:
        return False
    key = (id(a), id(b))
    hit = _EXTENDS_CACHE.get(key)
    if hit is not None:
        return hit
    res = _extends_full(a, b)
    _EXTENDS_CACHE[key] = res
    return res


def _extends_full(a, b):
    if _disjoint(a['first'], b['first']):
        return False
    if b['min'] == 0 and b['max'] == 0 and (a['min'] > 0 or a['max'] is None):
        return True
    if a['prefix'] and b['prefix']:
        common = common_prefix([a['prefix'], b['prefix']])
        if common and (len(a['prefix']) > len(common) or len(b['prefix']) > len(common)):
            a2 = desc_after(a, len(common))
            b2 = desc_after(b, len(common))
            if a2 is None or b2 is None:
                return False
            return _extends_plain(a2, b2)
    return _extends_plain(a, b)


def _extends_plain(a, b):
    if _disjoint(a['first'], b['first']):
        return False
    if b['lit'] is not None:
        bl = b['lit']
        if a['lit'] is not None:
            return a['lit'].startswith(bl) and len(a['lit']) > len(bl)
        return False
    if a['lit'] is not None:
        return False
    if a['first'] == b['first'] and a['first']:
        if a['min'] > b['min'] and (a['max'] is None or b['max'] is None or a['max'] >= b['max']):
            return True
        if b['max'] is not None and (a['max'] is None or a['max'] > b['max']):
            return True
    if a['prefix'] and b['prefix'] and a['prefix'].startswith(b['prefix']) and len(a['prefix']) > len(b['prefix']):
        return True
    return False


def rx_alphabet(rx):
    """All characters that can appear anywhere in a regex."""
    k = rx[0]
    if k == 'lit':
        return [(ord(rx[1]), ord(rx[1]))]
    if k == 'class':
        return rx[1]
    if k == 'named':
        return atom_ranges(rx)
    if k == 'cat':
        return atom_ranges(rx)
    if k == 'prop':
        return atom_ranges(rx)
    if k == 'seq':
        out = []
        for c in rx[1]:
            out.extend(rx_alphabet(c))
        return out
    if k == 'alt':
        out = []
        for c in rx[1]:
            out.extend(rx_alphabet(c))
        return out
    if k == 'rep':
        return rx_alphabet(rx[1])
    if k == 'empty':
        return []
    return []


def lower_file(grammar_path, node_types_path=None):
    g = json.load(open(grammar_path))
    nt = json.load(open(node_types_path)) if node_types_path and os.path.exists(node_types_path) else None
    L = Lowerer(g, nt)
    return L.lower()


# ===========================================================================
# report / CLI / census
# ===========================================================================

SUPPORTED_CONSTRUCTS = [
    "rules (STRING, PATTERN, TOKEN, IMMEDIATE_TOKEN, EOF)",
    "SEQ, CHOICE (ordered choice reordered for token longest-match)",
    "REPEAT, REPEAT1, optional via CHOICE(..., BLANK)",
    "FIELD, ALIAS (transparent: tree fields/aliases do not change the language)",
    "PREC, PREC_LEFT, PREC_RIGHT, PREC_DYNAMIC (transparent for acceptance; "
    "left-recursive SCCs are collapsed into a hub rule whose suffixes keep the "
    "declaration order, which encodes precedence tiers)",
    "SYMBOL references, direct and indirect (SCC) left recursion",
    "extras (skipped tokens) -> lazy trivia prefix on every token position",
    "word / keyword extraction -> keyword boundary guards + reserved-word "
    "exclusion on the word token",
    "regex: literals, classes, negated classes, \\d \\w \\s \\p{...} \\P{...}, "
    "repetitions (greedy/lazy, bounded), groups, (?i) / (?u) flags, \\n \\r \\t, "
    "\\xHH \\uHHHH \\UHHHHHHHH, POSIX-free class syntax",
    "Unicode general categories and XID_Start / XID_Continue / ID_Start / "
    "ID_Continue / Alphabetic / White_Space",
]

UNSUPPORTED_CONSTRUCTS = [
    "external_scanner (externals non-empty)",
    "grammar_inheritance (inherits present)",
    "reserved_word_context (RESERVED node)",
    "regex_lookaround ((?= / (?! / (?<= / (?<!)",
    "regex_class_set_op (&& / -- / ~~ class set operations)",
    "regex_posix_class ([:alpha:] etc.)",
    "regex_property (an unsupported \\p{...} property)",
    "regex_flag ((?x) / (?U))",
    "regex_inline_flags (an inline (?flags) form the lowerer does not scope)",
    "regex_word_boundary (\\b / \\B)",
    "regex_parse (a pattern the regex parser rejects)",
    "token_references_parser_rule (a token body referencing a parser rule)",
    "left_recursion_cycle / left_recursion_no_suffix / left_recursion_no_primary "
    "/ left_recursion_nullable_suffix",
    "extra_references_parser_rule (an extra that is not a token rule)",
    "unknown_rule_reference / node_type / rule_name",
]


def _constructs_by_name():
    return sorted(set(x.split(" ")[0] for x in UNSUPPORTED_CONSTRUCTS))


def lower_report(grammar_path, node_types_path=None, shape_captures=False):
    """Lower one grammar.json; returns (source_or_None, report)."""
    g = json.load(open(grammar_path, encoding="utf-8"))
    nt = None
    if node_types_path and os.path.exists(node_types_path):
        nt = json.load(open(node_types_path, encoding="utf-8"))
    lo = Lowerer(g, nt, shape_captures=shape_captures)
    err = None
    try:
        source = lo.lower()
    except Unsupported as ex:
        source = None
        err = ex
    except Exception as ex:  # a converter bug: report it as a tool error, not a construct
        source = None
        err = Unsupported("tool_error", "%s: %s" % (type(ex).__name__, str(ex)[:200]))
    report = {
        "grammar": g.get("name"),
        "lowered": err is None,
        "rules": len(g.get("rules", {})),
        "token_rules": sum(1 for v in lo.rule_kind.values() if v == "token"),
        "parser_rules": sum(1 for v in lo.rule_kind.values() if v == "parser"),
        "externals": len(g.get("externals", [])),
        "keywords": len(lo.keywords),
        "warnings": [list(w) for w in lo.warnings],
    }
    if err is not None:
        report["unsupported"] = [{"construct": c, "detail": d} for c, d in lo.unsupported] or [
            {"construct": err.name, "detail": err.detail}]
        report["construct"] = err.name
    return source, report


# -- shape comparison helpers ---------------------------------------------
# The `--shape-captures` profile names every capture `<rule>__<n>` (PARG
# rejects two captures of the same name in one sequence). These helpers turn
# a capture preorder into the tree-sitter named-node preorder.

_CAPTURE_SUFFIX = re.compile(r"__\d+$")


def shape_normalize(types, hidden=()):
    """Strip the shape capture suffix and drop hidden node types.

    Hidden = names starting with `_`, plus the grammar's `inline` and
    `supertypes` lists -- the same nodes tree-sitter leaves out of
    `named_children` (hidden rules still captured so their children stay in
    place in the preorder).
    """
    hidden = set(hidden)
    out = []
    for t in types:
        base = _CAPTURE_SUFFIX.sub("", t)
        if base.startswith("_") or base in hidden:
            continue
        out.append(base)
    return out


def shape_hidden_types(grammar):
    """Node types tree-sitter hides from the named tree."""
    return set(grammar.get("inline", [])) | set(grammar.get("supertypes", []))


def shape_named_extras(grammar, node_types):
    """Named extra node types (e.g. `comment`).

    tree-sitter keeps named extras in the tree as named nodes; the PARG
    lowering glues trivia (`glue trivia ...`), so they are the one expected
    difference between the two trees.
    """
    names = set()
    for e in grammar.get("extras", []):
        if e.get("type") == "SYMBOL":
            names.add(e.get("name"))
        elif e.get("type") == "STRING":
            names.add(e.get("value"))
    named = {nt.get("type") for nt in (node_types or []) if nt.get("named")}
    return names & named


def cmd_lower(args):
    src, rep = lower_report(args.grammar, args.node_types, args.shape_captures)
    if args.report:
        json.dump(rep, open(args.report, "w", encoding="utf-8"), indent=1)
    if src is None:
        u = rep.get("unsupported", [{}])[0]
        sys.stderr.write("ts2parg: unsupported construct %s: %s\n" % (u.get("construct"), u.get("detail")))
        return 1
    if args.output:
        open(args.output, "w", encoding="utf-8").write(src)
    else:
        sys.stdout.write(src)
    return 0


def cmd_compile(args):
    import subprocess
    src, rep = lower_report(args.grammar, args.node_types, args.shape_captures)
    if args.report:
        json.dump(rep, open(args.report, "w", encoding="utf-8"), indent=1)
    if src is None:
        u = rep.get("unsupported", [{}])[0]
        sys.stderr.write("ts2parg: unsupported construct %s: %s\n" % (u.get("construct"), u.get("detail")))
        return 1
    parg_path = args.parg or (args.output + ".parg")
    open(parg_path, "w", encoding="utf-8").write(src)
    out = args.output
    r = subprocess.run([args.parsanol, "parg", "compile", parg_path, "-o", out],
                       capture_output=True, text=True)
    sys.stderr.write(r.stderr)
    if r.returncode != 0:
        sys.stderr.write(r.stdout)
        return r.returncode
    sys.stdout.write(r.stdout)
    return 0


def cmd_constructs(_args):
    print(json.dumps({
        "supported": SUPPORTED_CONSTRUCTS,
        "unsupported": UNSUPPORTED_CONSTRUCTS,
    }, indent=1))
    return 0


def cmd_census(args):
    pins = json.load(open(args.pins, encoding="utf-8"))
    if "languages" in pins:
        pins = pins["languages"]
    languages = {}
    import hashlib
    for lang in sorted(pins):
        entry = pins[lang]
        gpath = os.path.join(args.pack, lang, "grammar.json")
        rec = {"repo": entry.get("repo"), "rev": entry.get("rev")}
        if entry.get("directory"):
            rec["directory"] = entry["directory"]
        if not os.path.exists(gpath):
            rec["status"] = "unavailable"
            rec["reason"] = "grammar.json not committed at the pinned rev"
            languages[lang] = rec
            continue
        rec["sha256"] = hashlib.sha256(open(gpath, "rb").read()).hexdigest()
        try:
            _src, rep = lower_report(gpath, os.path.join(args.pack, lang, "node-types.json"))
        except Exception as ex:  # malformed grammar.json
            rec["status"] = "unsupported"
            rec["construct"] = "invalid_grammar_json"
            rec["detail"] = "%s: %s" % (type(ex).__name__, str(ex)[:160])
            languages[lang] = rec
            continue
        if rep["lowered"]:
            rec["status"] = "lowered"
            rec["rules"] = rep["rules"]
            rec["token_rules"] = rep["token_rules"]
            rec["parser_rules"] = rep["parser_rules"]
        else:
            rec["status"] = "unsupported"
            rec["construct"] = rep.get("construct")
            rec["detail"] = "; ".join(
                "%s (%s)" % (u["construct"], u["detail"]) for u in rep.get("unsupported", [])[:3])[:300]
            rec["rules"] = rep["rules"]
        languages[lang] = rec
    from collections import Counter
    by = Counter(v.get("construct", "unavailable") for v in languages.values() if v["status"] == "unsupported")
    summary = {
        "total_languages": len(pins),
        "lowered": sum(1 for v in languages.values() if v["status"] == "lowered"),
        "unsupported": sum(1 for v in languages.values() if v["status"] == "unsupported"),
        "unavailable": sum(1 for v in languages.values() if v["status"] == "unavailable"),
        "by_construct": dict(by.most_common()),
    }
    ledger = {
        "schema": "parsanol-ts2parg-census/1",
        "tool": "tools/ts2parg",
        "pack": args.pack_name or "tree-sitter-language-pack",
        "summary": summary,
        "languages": languages,
    }
    json.dump(ledger, open(args.output, "w", encoding="utf-8"), indent=1, sort_keys=True)
    if args.md:
        lines = []
        lines.append("# tree-sitter grammar.json -> PARG coverage census")
        lines.append("")
        lines.append("Generated by `tools/ts2parg census`. Pack: %s; %d languages pinned."
                     % (ledger["pack"], summary["total_languages"]))
        lines.append("")
        lines.append("| status | count |")
        lines.append("|---|---:|")
        lines.append("| lowered mechanically | %d |" % summary["lowered"])
        lines.append("| unsupported construct (named) | %d |" % summary["unsupported"])
        lines.append("| grammar.json unavailable upstream | %d |" % summary["unavailable"])
        lines.append("")
        lines.append("## Unsupported constructs (first named construct per grammar)")
        lines.append("")
        lines.append("| construct | grammars |")
        lines.append("|---|---:|")
        for k, v in by.most_common():
            lines.append("| `%s` | %d |" % (k, v))
        lines.append("")
        lines.append("## Lowered languages")
        lines.append("")
        lowered = sorted(k for k, v in languages.items() if v["status"] == "lowered")
        lines.append(", ".join("`%s`" % x for x in lowered))
        lines.append("")
        open(args.md, "w", encoding="utf-8").write("\n".join(lines) + "\n")
    print(json.dumps(summary, indent=1))
    return 0


def build_parser():
    import argparse
    ap = argparse.ArgumentParser(prog="ts2parg", description="tree-sitter grammar.json -> PARG converter")
    sub = ap.add_subparsers(dest="cmd", required=True)
    lo = sub.add_parser("lower", help="emit a .parg grammar source")
    lo.add_argument("grammar")
    lo.add_argument("--node-types")
    lo.add_argument("-o", "--output")
    lo.add_argument("--report")
    lo.add_argument("--shape-captures", action="store_true",
                    help="explicit `( ... ) as <rule>` captures on every named rule (shape comparison profile)")
    lo.set_defaults(func=cmd_lower)
    co = sub.add_parser("compile", help="lower and compile to a PARG artifact JSON")
    co.add_argument("grammar")
    co.add_argument("--node-types")
    co.add_argument("-o", "--output", required=True)
    co.add_argument("--parg")
    co.add_argument("--report")
    co.add_argument("--shape-captures", action="store_true")
    co.add_argument("--parsanol", default="parsanol")
    co.set_defaults(func=cmd_compile)
    ce = sub.add_parser("census", help="lower every grammar.json of a pack and write the coverage ledger")
    ce.add_argument("--pack", required=True)
    ce.add_argument("--pins", required=True)
    ce.add_argument("-o", "--output", required=True)
    ce.add_argument("--md")
    ce.add_argument("--pack-name")
    ce.set_defaults(func=cmd_census)
    cs = sub.add_parser("constructs", help="list the supported and named-unsupported constructs")
    cs.set_defaults(func=cmd_constructs)
    return ap


def main(argv=None):
    ap = build_parser()
    args = ap.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
