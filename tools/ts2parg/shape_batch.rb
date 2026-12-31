# Parse the shape-profile cases through a just-compiled PARG source and dump
# the capture preorder (Hash keys, depth first) for shape comparison.
# Usage: ruby shape_batch.rb PARG CASES.json OUT.json
require "json"
require "parsanol"
require "timeout"

source = File.read(ARGV[0], encoding: Encoding::UTF_8)
document = Parsanol::PARG::Parser.new(source).parse
result = Parsanol::PARG::Compiler.compile(document, tables_dir: nil)
artifact = Parsanol::PARG::Artifact.from_json(JSON.generate(result.envelope))
cases = JSON.parse(File.read(ARGV[1]))
limit = (ENV["CASE_TIMEOUT"] || "3").to_f

def preorder(obj, out)
  case obj
  when Hash
    obj.each { |k, v| out << k.to_s; preorder(v, out) }
  when Array
    obj.each { |x| preorder(x, out) }
  end
  out
end

res = {}
cases.each do |c|
  begin
    tree = Timeout.timeout(limit) { artifact.parse("main", c["text"]) }
    res[c["id"]] = { "ok" => true, "types" => preorder(tree, []) }
  rescue Timeout::Error
    res[c["id"]] = { "ok" => false, "error" => "timeout" }
  rescue => e
    res[c["id"]] = { "ok" => false, "error" => "#{e.class}: #{e.message[0, 160]}" }
  end
end
File.write(ARGV[2], JSON.generate(res))
