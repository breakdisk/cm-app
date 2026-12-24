import { afterEach, describe, expect, it } from "@jest/globals";
import { loadBarcodeReader, type BarcodeReader } from "./barcode-reader";

const bundled: BarcodeReader = { detect: async () => [{ rawValue: "bundled" }] };
const scope = globalThis as { BarcodeDetector?: unknown };

function browserReader(formats: () => Promise<string[]>) {
  return class {
    static getSupportedFormats = formats;
    detect = async () => [{ rawValue: "browser" }];
  };
}

const readWith = async () => (await loadBarcodeReader(async () => bundled)).detect({} as HTMLVideoElement);

describe("loadBarcodeReader", () => {
  afterEach(() => { delete scope.BarcodeDetector; });

  it("uses the bundled reader where the browser has none, as on Windows", async () => {
    expect(await readWith()).toEqual([{ rawValue: "bundled" }]);
  });
  it("uses the browser's reader when it knows the label codes", async () => {
    scope.BarcodeDetector = browserReader(async () => ["code_128", "ean_13", "qr_code"]);
    expect(await readWith()).toEqual([{ rawValue: "browser" }]);
  });
  it("does not trust a browser reader that knows too few codes or fails", async () => {
    scope.BarcodeDetector = browserReader(async () => []);
    expect(await readWith()).toEqual([{ rawValue: "bundled" }]);
    scope.BarcodeDetector = browserReader(async () => { throw new Error("not available"); });
    expect(await readWith()).toEqual([{ rawValue: "bundled" }]);
  });
  it("passes on that the bundled reader could not be loaded", async () => {
    await expect(loadBarcodeReader(async () => { throw new Error("offline"); })).rejects.toThrow("offline");
  });
});
