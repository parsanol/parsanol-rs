#!/usr/bin/env python3
"""Unit tests for tools/ts2parg (python3 -m unittest)."""
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ts2parg as T  # noqa: E402


def grammar(rules, **kw):
    g = {"name": kw.pop("name", "mini"), "rules": rules, "extras": kw.pop("extras", [])}
    g.update(kw)
    return g


def rule(typ, **kw):
    return dict(type=typ, **kw)


def lower(g):
    return T.Lowerer(g).lower()


class RegexLowering(unittest.TestCase):
    def test_class_range_to_hex_ranges(self):
        ast = T.RegexParser("[a-zA-Z_]").parse()
        self.assertEqual(T.emit_parg(T.Lowerer(grammar({})).regex_to_ast(ast), 0),
                         "( %x41-5A / %x5F / %x61-7A )")

    def test_shorthand_classes_stay_compact(self):
        lo = T.Lowerer(grammar({}))
        self.assertEqual(T.emit_parg(lo.regex_to_ast(T.RegexParser(r"\d+").parse()), 0), "1*( \\d )")
        self.assertEqual(T.emit_parg(lo.regex_to_ast(T.RegexParser(r"\s").parse()), 0), "\\s")
        self.assertEqual(T.emit_parg(lo.regex_to_ast(T.RegexParser(r"\w*").parse()), 0), "*( \\w )")

    def test_general_category(self):
        lo = T.Lowerer(grammar({}))
        self.assertEqual(T.emit_parg(lo.regex_to_ast(T.RegexParser(r"\p{L}").parse()), 0), "%p{L}")

    def test_case_insensitive_literal_and_class(self):
        lo = T.Lowerer(grammar({}))
        self.assertEqual(T.emit_parg(lo.regex_ast(r"(?i)abc"), 0), '%i"abc"')

    def test_negated_class_complement(self):
        lo = T.Lowerer(grammar({}))
        out = T.emit_parg(lo.regex_to_ast(T.RegexParser(r"[^ab]").parse()), 0)
        self.assertIn("%x", out)
        self.assertNotIn("0x", out)

    def test_bounded_repetition(self):
        lo = T.Lowerer(grammar({}))
        self.assertEqual(T.emit_parg(lo.regex_to_ast(T.RegexParser(r"[a-f0-9]{4}").parse()), 0),
                         "4*4( ( %x30-39 / %x61-66 ) )")

    def test_alternation_longest_first(self):
        lo = T.Lowerer(grammar({}))
        ast = lo.regex_to_ast(T.RegexParser(r"foo|foobar").parse())
        self.assertEqual(T.emit_parg(lo.reorder_choices(ast, {}, set()), 0), '"foobar" / "foo"')

    def test_unsupported_lookaround_is_named(self):
        with self.assertRaises(T.Unsupported) as cm:
            T.RegexParser(r"(?=a)").parse()
        self.assertEqual(cm.exception.name, "regex_lookaround")

    def test_unsupported_class_set_op_is_named(self):
        with self.assertRaises(T.Unsupported) as cm:
            T.RegexParser(r"[a-z--[aeiou]]").parse()
        self.assertEqual(cm.exception.name, "regex_class_set_op")

    def test_unsupported_property_is_named(self):
        with self.assertRaises(T.Unsupported) as cm:
            T.RegexParser(r"\p{Emoji}").parse()
        self.assertEqual(cm.exception.name, "regex_property")


class Lowering(unittest.TestCase):
    def test_sequence_choice_repeat(self):
        g = grammar({
            "r": rule("SEQ", members=[
                rule("STRING", value="["),
                rule("REPEAT", content=rule("CHOICE", members=[
                    rule("SYMBOL", name="item"), rule("STRING", value=",")])),
                rule("STRING", value="]"),
            ]),
            "item": rule("TOKEN", content=rule("PATTERN", value="[a-z]+")),
        })
        out = lower(g)
        self.assertIn('r = "[" *( item / "," ) "]"', out)
        self.assertIn('atomic item = 1*( %x61-7A )', out)

    def test_blank_choice_becomes_optional(self):
        g = grammar({"r": rule("CHOICE", members=[
            rule("STRING", value="a"), rule("BLANK")])})
        self.assertIn("r = [ \"a\" ]", lower(g))

    def test_externals_fail_by_name(self):
        g = grammar({"r": rule("STRING", value="a")}, externals=[{"type": "SYMBOL", "name": "indent"}])
        with self.assertRaises(T.Unsupported) as cm:
            lower(g)
        self.assertEqual(cm.exception.name, "external_scanner")

    def test_inherits_fail_by_name(self):
        g = grammar({"r": rule("STRING", value="a")}, inherits=["javascript"])
        with self.assertRaises(T.Unsupported) as cm:
            lower(g)
        self.assertEqual(cm.exception.name, "grammar_inheritance")

    def test_reserved_node_fails_by_name(self):
        g = grammar({"r": rule("RESERVED", content=rule("SYMBOL", name="id"), context_name="properties")})
        with self.assertRaises(T.Unsupported) as cm:
            lower(g)
        self.assertEqual(cm.exception.name, "reserved_word_context")

    def test_direct_left_recursion_kept(self):
        g = grammar({
            "e": rule("CHOICE", members=[
                rule("SEQ", members=[rule("SYMBOL", name="e"), rule("STRING", value="+"),
                                     rule("SYMBOL", name="t")]),
                rule("SYMBOL", name="t")]),
            "t": rule("PATTERN", value="[0-9]+"),
        })
        out = lower(g)
        self.assertIn("e = e \"+\" t / t", out)

    def test_indirect_left_recursion_collapses_to_hub(self):
        g = grammar({
            "_expression": rule("CHOICE", members=[
                rule("SYMBOL", name="binary_expression"),
                rule("SYMBOL", name="identifier")]),
            "binary_expression": rule("PREC_LEFT", value=1, content=rule("SEQ", members=[
                rule("SYMBOL", name="_expression"), rule("STRING", value="+"),
                rule("SYMBOL", name="_expression")])),
            "identifier": rule("PATTERN", value="[a-z]+"),
        }, supertypes=["_expression"])
        out = lower(g)
        self.assertIn("_expression = _expression \"+\" _expression / identifier", out)

    def test_extras_trivia_and_glue(self):
        g = grammar({
            "r": rule("SEQ", members=[rule("STRING", value="a"), rule("STRING", value="b")]),
            "comment": rule("TOKEN", content=rule("SEQ", members=[
                rule("STRING", value="//"), rule("PATTERN", value="[^\\n]*")])),
        }, extras=[rule("PATTERN", value="\\s"), rule("SYMBOL", name="comment")])
        out = lower(g)
        self.assertIn("glue trivia comment", out)
        self.assertIn("trivia = \\s / comment", out)
        self.assertIn('r = *?( trivia ) "a" *?( trivia ) "b"', out)
        # no skip declaration: trivia references are capture-free via glue
        self.assertNotIn("skip = trivia", out)

    def test_immediate_token_gets_no_trivia_prefix(self):
        g = grammar({
            "r": rule("SEQ", members=[rule("STRING", value='"'),
                                       rule("SYMBOL", name="content"),
                                       rule("STRING", value='"')]),
            "content": rule("IMMEDIATE_TOKEN", content=rule("PATTERN", value="[^\"\\n]+")),
        }, extras=[rule("PATTERN", value="\\s")])
        out = lower(g)
        # the token right after the opening quote must not skip trivia
        self.assertIn('"\\"" content', out)

    def test_keyword_guard_and_reserved_exclusion(self):
        g = grammar({
            "_expression": rule("CHOICE", members=[
                rule("SYMBOL", name="identifier"), rule("SYMBOL", name="nil")]),
            "identifier": rule("PATTERN", value="[a-z_]+"),
            "nil": rule("STRING", value="nil"),
        }, word="identifier", reserved={"global": [rule("STRING", value="nil")]})
        out = lower(g)
        self.assertIn('atomic nil = "nil" !( _ts_wordcont )', out)
        self.assertIn('!( "nil" !( _ts_wordcont ) )', out)
        self.assertIn("atomic _ts_wordcont = ( %x5F / %x61-7A )", out)

    def test_eof_and_blank(self):
        g = grammar({
            "r": rule("CHOICE", members=[rule("STRING", value="\u0000"), rule("STRING", value=";")]),
        })
        out = lower(g)
        self.assertIn('!( %x00-D7FF / %xE000-10FFFF )', out)

    def test_field_and_alias_are_transparent(self):
        g = grammar({
            "r": rule("SEQ", members=[
                rule("FIELD", name="left", content=rule("SYMBOL", name="num")),
                rule("ALIAS", content=rule("STRING", value="+"), named=True, value="plus"),
                rule("FIELD", name="right", content=rule("SYMBOL", name="num"))]),
            "num": rule("PATTERN", value="[0-9]+"),
        })
        out = lower(g)
        self.assertIn("r = num \"+\" num", out)

    def test_rule_name_colliding_with_parg_keyword_is_renamed(self):
        g = grammar({"entry": rule("STRING", value="a"), "state": rule("STRING", value="b")})
        out = lower(g)
        self.assertIn('ts_entry = "a"', out)
        self.assertIn('ts_state = "b"', out)


class ShapeCaptures(unittest.TestCase):
    def test_normalize_strips_suffix_and_hidden(self):
        self.assertEqual(
            T.shape_normalize(["document__7", "_value__8", "pair__10", "number__1"],
                              hidden={"_value"}),
            ["document", "pair", "number"])

    def test_hidden_types_and_named_extras(self):
        g = grammar({}, inline=["inl"], supertypes=["_value"],
                    extras=[rule("SYMBOL", name="comment"), rule("PATTERN", value="\\s")])
        self.assertEqual(T.shape_hidden_types(g), {"inl", "_value"})
        nt = [{"type": "comment", "named": True}, {"type": "string", "named": True}]
        self.assertEqual(T.shape_named_extras(g, nt), {"comment"})

    def test_capture_names_are_unique(self):
        # the same token rule twice in one sequence must not repeat a capture name
        g = grammar({
            "document": rule("REPEAT", content=rule("SYMBOL", name="pair")),
            "pair": rule("SEQ", members=[rule("SYMBOL", name="string"), rule("STRING", value=":"),
                                         rule("SYMBOL", name="string")]),
            "string": rule("TOKEN", content=rule("PATTERN", value="[a-z]+")),
        })
        out = T.Lowerer(g, shape_captures=True).lower()
        names = re.findall(r"as (\w+)", out)
        self.assertEqual(len(names), len(set(names)))
        self.assertTrue(any(n.startswith("string__") for n in names))
        self.assertTrue(any(n.startswith("document__") for n in names))
        self.assertIn('( string ) as string__', out)


class EndToEnd(unittest.TestCase):
    """Compiles a small grammar through the installed parsanol CLI when present."""

    def setUp(self):
        if shutil.which("parsanol") is None:
            self.skipTest("parsanol CLI not installed")

    def test_json_like_grammar_parses_and_rejects(self):
        g = grammar({
            "document": rule("REPEAT", content=rule("SYMBOL", name="_value")),
            "_value": rule("CHOICE", members=[
                rule("SYMBOL", name="object"), rule("SYMBOL", name="number"),
                rule("SYMBOL", name="string")]),
            "object": rule("SEQ", members=[
                rule("STRING", value="{"),
                rule("CHOICE", members=[
                    rule("SEQ", members=[rule("SYMBOL", name="pair"),
                                         rule("REPEAT", content=rule("SEQ", members=[
                                             rule("STRING", value=","), rule("SYMBOL", name="pair")]))]),
                    rule("BLANK")]),
                rule("STRING", value="}")]),
            "pair": rule("SEQ", members=[rule("SYMBOL", name="string"), rule("STRING", value=":"),
                                         rule("SYMBOL", name="_value")]),
            "string": rule("CHOICE", members=[
                rule("SEQ", members=[rule("STRING", value='"'), rule("SYMBOL", name="_content"),
                                     rule("STRING", value='"')]),
                rule("SEQ", members=[rule("STRING", value='"'), rule("STRING", value='"')])]),
            "_content": rule("REPEAT1", content=rule("SYMBOL", name="content")),
            "content": rule("IMMEDIATE_TOKEN", content=rule("PATTERN", value="[^\\\"\\n]+")),
            "number": rule("TOKEN", content=rule("PATTERN", value="-?[0-9]+")),
        }, extras=[rule("PATTERN", value="\\s")])
        with tempfile.TemporaryDirectory() as d:
            gp = os.path.join(d, "grammar.json")
            import json
            json.dump(g, open(gp, "w"))
            parg = os.path.join(d, "mini.parg")
            art = os.path.join(d, "mini.json")
            r = T.main(["compile", gp, "-o", art, "--parg", parg])
            self.assertEqual(r, 0)
            self.assertTrue(os.path.exists(art))
            script = os.path.join(d, "run.rb")
            open(script, "w").write(
                'require "parsanol"; require "json"\n'
                'a = Parsanol::PARG::Artifact.from_json(File.read(ARGV[0]))\n'
                'ARGV[1..].each { |s| begin; a.parse("main", s); puts "A #{s.inspect}"; '
                'rescue Parsanol::ParseFailed; puts "R #{s.inspect}"; end }\n')
            r = subprocess.run(["ruby", script, art, '{"a": 1}', '""', '[1]', '{"a":}'],
                               capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            lines = r.stdout.strip().splitlines()
            self.assertEqual(lines, ['A "{\\"a\\": 1}"', 'A "\\"\\""', 'R "[1]"', 'R "{\\"a\\":}"'])


if __name__ == "__main__":
    unittest.main()
