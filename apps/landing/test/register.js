/* eslint-disable @typescript-eslint/no-require-imports -- a plain Node preload, CommonJS by nature */
// Lets `node --test` load this app's TS/TSX. Landing has no test runner and takes
// no new dependency for one; sucrase already ships with tailwindcss.
const Module = require("node:module");
const fs = require("node:fs");
const path = require("node:path");
const { transform } = require("sucrase");

const compile = (m, file) =>
  m._compile(
    transform(fs.readFileSync(file, "utf8"), {
      transforms: ["typescript", "jsx", "imports"],
      jsxRuntime: "automatic",
      production: true,
    }).code,
    file,
  );
require.extensions[".ts"] = compile;
require.extensions[".tsx"] = compile;

const resolve = Module._resolveFilename;
Module._resolveFilename = function (request, ...rest) {
  if (request.startsWith("@/")) request = path.join(__dirname, "../src", request.slice(2));
  return resolve.call(this, request, ...rest);
};
