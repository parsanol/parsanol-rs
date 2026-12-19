# frozen_string_literal: true

# rs#298 slice 2: the document-parity wire. Dumps the Ruby parser's
# DOCUMENT structure (grammar name/version, entries, embedded tests,
# and each rule's AST as nested nodes) for a .parg source:
#
#   ruby tools/dump_parg_document.rb corpus/conformance/x.parg \
#     parsanol/tests/fixtures/doc_parity/x.document.json
#
# The Rust parser's parity test diffs against it, like the token
# fixtures. Regenerate in the same PR as any Ruby parser change.
$LOAD_PATH.unshift File.expand_path("../parsanol", __dir__) if ENV["PARSANOL_LIB"]
require "parsanol"
require "json"

def node_to_h(node)
  case node.kind
  when :lit then { "kind" => "lit", "text" => node.a, "fold" => node.b == true }
  when :class
    hash = { "kind" => "class", "ranges" => node.a }
    hash["fold"] = true if node.b
    hash
  when :category, :named_class, :shorthand
    hash = { "kind" => node.kind.to_s, "code" => node.a }
    hash["fold"] = true if node.b
    hash
  when :boundary then { "kind" => "boundary", "positive" => node.a }
  when :seq then { "kind" => "seq", "items" => node.a.map { |c| node_to_h(c) } }
  when :alt then { "kind" => "alt", "branches" => node.a.map { |c| node_to_h(c) } }
  when :rep then { "kind" => "rep", "min" => node.b, "max" => node.c, "child" => node_to_h(node.a) }
  when :opt then { "kind" => "opt", "child" => node_to_h(node.a) }
  when :pred
    hash = { "kind" => "pred", "positive" => node.a == true, "child" => node_to_h(node.b) }
    hash["behind"] = true if node.c == :behind
    hash
  when :cap then { "kind" => "cap", "name" => node.a, "child" => node_to_h(node.b) }
  when :ref then { "kind" => "ref", "name" => node.a }
  when :table then { "kind" => "table", "table" => node.a, "column" => node.b }
  when :state_scope then { "kind" => "state_scope", "child" => node_to_h(node.a) }
  when :set
    { "kind" => "set", "slot" => node.a, "key" => node.c,
      "value" => node.b.is_a?(String) ? node.b : nil,
      "child" => node.b.is_a?(Parsanol::PARG::Node) ? node_to_h(node.b) : nil }
  when :state_push
    { "kind" => "state_push", "slot" => node.a,
      "value" => node.b.is_a?(String) ? node.b : nil,
      "child" => node.b.is_a?(Parsanol::PARG::Node) ? node_to_h(node.b) : nil }
  when :state_pop, :state_peek, :state_shift, :state_inc, :state_dec
    { "kind" => node.kind.to_s, "slot" => node.a }
  when :state_count then { "kind" => "state_count", "slot" => node.a, "value" => node.b }
  when :state_copy then { "kind" => "state_copy", "src" => node.a, "dst" => node.b }
  when :state_eq then { "kind" => "state_eq", "slot" => node.a, "key" => node.c, "value" => node.b }
  when :state_match then { "kind" => "state_match", "slot" => node.a, "key" => node.b }
  when :switch
    arms = node.b.map do |matcher, rule|
      if matcher == :default
        { "type" => "default", "value" => nil, "op" => nil, "operand" => nil,
          "text" => nil, "int" => nil, "slot" => nil, "rule" => rule }
      elsif matcher.is_a?(Array)
        _tag, op, kind, value = matcher
        { "type" => "cond", "value" => nil, "op" => op, "operand" => kind.to_s,
          "text" => kind == :text ? value : nil,
          "int" => kind == :int ? value : nil,
          "slot" => kind == :slot ? value : nil,
          "rule" => rule }
      else
        { "type" => "literal", "value" => matcher, "op" => nil, "operand" => nil,
          "text" => nil, "int" => nil, "slot" => nil, "rule" => rule }
      end
    end
    { "kind" => "switch", "slot" => node.a, "key" => node.c, "arms" => arms }
  else raise "unknown node kind #{node.kind}"
  end
end

source_path = ARGV.fetch(0)
out_path = ARGV.fetch(1)
document = Parsanol::PARG::Parser.new(File.read(source_path)).parse
File.write(out_path, JSON.generate(
  "grammar_name" => document.grammar_name,
  "version" => document.version,
  "entries" => document.entries,
  "tests" => document.tests.map do |test|
    { "kind" => test.kind, "entry" => test.entry, "input" => test.input, "expect" => test.expect }
  end,
  "rules" => document.rules.transform_values { |node| node_to_h(node) },
  "bindings" => document.bindings.transform_values do |list|
    list.map do |binding|
      { "capture" => binding.capture, "path" => binding.path, "type" => binding.type,
        "card" => binding.card, "preprocess" => binding.preprocess }
    end
  end,
  "preprocess" => document.preprocess,
  "resyncs" => document.resyncs.transform_values { |node| node_to_h(node) },
  "uses" => document.uses,
  "skip_declaration" => document.skip_declaration ? node_to_h(document.skip_declaration) : nil,
  "skip_capture" => document.skip_capture_key&.to_s,
  "own_entries" => document.own_entries,
))
puts "#{source_path}: #{document.rules.size} rules, #{document.entries.size} entries"
