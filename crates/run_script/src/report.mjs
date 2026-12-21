// Loaded by Node before the script. Reports everything the script prints or throws together with
// the line of the script it came from.
import { readFileSync, writeSync } from "node:fs";
import { dirname, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { formatWithOptions, inspect } from "node:util";

const { PITH_SCRIPT: script, PITH_SCRIPT_MARKER: marker } = process.env;
delete process.env.PITH_SCRIPT;
delete process.env.PITH_SCRIPT_MARKER;

// Node also loads this file in the script's workers and forks, where the variables are gone.
if (marker) {
  report();
}

function report() {
  // Taken now, because a script may replace them.
  const { stringify } = JSON;
  const { from } = Buffer;

  function send(event) {
    let bytes = from(`\n${marker}${stringify(event)}\n`);
    while (bytes.length > 0) {
      try {
        bytes = bytes.subarray(writeSync(1, bytes));
      } catch (error) {
        // The pipe is full until the editor reads from it.
        if (error.code !== "EAGAIN") throw error;
      }
    }
  }

  function lineInScript(trace) {
    for (const [, file, line] of trace.matchAll(/((?:file:\/\/)?(?:\/|[A-Z]:\\)[^\n]*?):(\d+)(?::\d+)?\)?$/gm)) {
      if (file === script || (file.startsWith("file:") && fileURLToPath(file) === script)) {
        return Number(line);
      }
    }
  }

  // Top level code of an imported file has no caller in the script, so it belongs to the import.
  function importInScript(trace) {
    const source = readFileSync(script, "utf8");
    for (const match of source.matchAll(/(?:\bfrom|\bimport)\s*\(?\s*(["'])(.+?)\1/g)) {
      const name = match[2];
      const mentioned = name.startsWith(".")
        ? trace.includes(fileURLToPath(new URL(name, pathToFileURL(script)))) ||
          trace.includes(new URL(name, pathToFileURL(script)).href)
        : trace.includes(`'${name}'`);
      if (mentioned) {
        return source.slice(0, match.index + match[0].length).split("\n").length;
      }
    }
  }

  function lineOf(trace) {
    return lineInScript(trace) ?? importInScript(trace);
  }

  function callingLine() {
    const { stackTraceLimit, prepareStackTrace } = Error;
    Error.stackTraceLimit = Infinity;
    Error.prepareStackTrace = undefined;
    const { stack } = new Error();
    Error.stackTraceLimit = stackTraceLimit;
    Error.prepareStackTrace = prepareStackTrace;
    return lineOf(stack);
  }

  const levels = { log: "log", info: "log", debug: "log", warn: "warning", error: "error" };
  for (const [method, level] of Object.entries(levels)) {
    console[method] = (...values) =>
      send({
        level,
        line: callingLine(),
        text: formatWithOptions({ breakLength: Infinity, compact: true }, ...values),
        details: formatWithOptions({ depth: 4 }, ...values),
      });
  }

  for (const [stream, level] of [
    [process.stdout, "log"],
    [process.stderr, "error"],
  ]) {
    stream.write = (chunk, encoding, callback) => {
      const text = typeof chunk === "string" ? chunk : from(chunk).toString();
      send({ level, line: callingLine(), text, details: text });
      const done = typeof encoding === "function" ? encoding : callback;
      if (done) process.nextTick(done);
      return true;
    };
  }

  process.on("uncaughtExceptionMonitor", (error) => {
    const details = inspect(error);
    if (!(error instanceof Error)) {
      send({ level: "error", text: `Uncaught ${details}`, details });
      return;
    }
    const message = String(error.message)
      .split(" imported from ")[0]
      .replaceAll(dirname(script) + sep, `.${sep}`);
    send({
      level: "error",
      line: lineOf(`${error.stack}\n${details}`),
      text: message ? `${error.name}: ${message}` : error.name,
      details,
    });
  });
}
