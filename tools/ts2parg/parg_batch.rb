# Batch-compile PARG sources and run corpus cases through the compiled
# artifacts in one Ruby process (native engine via the parsanol gem).
# Usage: ruby parg_batch.rb JOBS.json OUT.json
require "json"
require "parsanol"
require "timeout"

jobs = JSON.parse(File.read(ARGV[0]))
out = {}
limit = (ENV["CASE_TIMEOUT"] || "3").to_f

jobs["jobs"].each do |job|
  lang = job["lang"]
  rec = { "compile" => nil, "results" => {} }
  out[lang] = rec
  begin
    source = File.read(job["parg"], encoding: Encoding::UTF_8)
    document = Parsanol::PARG::Parser.new(source).parse
    result = Parsanol::PARG::Compiler.compile(document, tables_dir: nil)
    envelope = result.envelope
    if job["artifact_out"]
      File.write(job["artifact_out"], Parsanol::PARG::Compiler.seal_json(envelope), encoding: Encoding::UTF_8)
    end
    artifact = Parsanol::PARG::Artifact.from_json(JSON.generate(envelope))
    rec["compile"] = { "ok" => true, "checksum" => envelope["checksum"], "entries" => envelope["entries"].keys }
  rescue Parsanol::PARG::CompileError, Parsanol::PARG::ParseError => e
    rec["compile"] = { "ok" => false, "error" => "#{e.class}: #{e.message[0, 600]}" }
    next
  rescue => e
    rec["compile"] = { "ok" => false, "error" => "#{e.class}: #{e.message[0, 600]}" }
    next
  end
  entry = job["entry"] || "main"
  (job["cases"] || []).each do |c|
    begin
      Timeout.timeout(limit) { artifact.parse(entry, c["text"]) }
      rec["results"][c["id"]] = { "status" => "accept" }
    rescue Parsanol::ParseFailed => e
      rec["results"][c["id"]] = { "status" => "reject", "reason" => e.class.name }
    rescue Timeout::Error
      rec["results"][c["id"]] = { "status" => "timeout" }
    rescue SystemStackError
      rec["results"][c["id"]] = { "status" => "stack" }
    rescue => e
      rec["results"][c["id"]] = { "status" => "error", "reason" => "#{e.class}: #{e.message[0, 120]}" }
    end
  end
  puts "#{lang}: compile=#{rec['compile']['ok']} cases=#{rec['results'].size}" if ENV["VERBOSE"]
end
File.write(ARGV[1], JSON.generate(out))
