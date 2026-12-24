/* eslint-disable @typescript-eslint/no-require-imports -- a plain Node preload, CommonJS by nature */
// Loads modules the way Next does for a server page: React's server build, and
// a "use client" file as a reference to it instead of its code.
require("./register.js");
const Module = require("node:module");
const fs = require("node:fs");

// React's server builds inside Next, by path: a path skips the package's own conditions.
const SERVER_BUILD = {
  react: "next/dist/compiled/react/react.react-server.js",
  "react/jsx-runtime": "next/dist/compiled/react/jsx-runtime.react-server.js",
  "react-dom": "next/dist/compiled/react-dom/react-dom.react-server.js",
  "next/navigation": "next/dist/client/components/navigation.react-server",
};
const flight = "next/dist/compiled/react-server-dom-webpack/server.node";
const resolve = Module._resolveFilename;
Module._resolveFilename = function (request, ...rest) {
  return resolve.call(this, SERVER_BUILD[request] ?? request, ...rest);
};

const compile = require.extensions[".tsx"];
require.extensions[".tsx"] = (m, file) => {
  if (!/^\uFEFF?["']use client["']/.test(fs.readFileSync(file, "utf8"))) return compile(m, file);
  m.exports = require(flight).createClientModuleProxy(file);
};
