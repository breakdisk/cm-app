/**
 * Reads barcodes from the camera. Chrome on Android has its own reader; Chrome
 * and Edge on Windows, Firefox and Safari do not, so those load a bundled one.
 */
export interface BarcodeReader {
  detect(source: HTMLVideoElement): Promise<Array<{ rawValue: string }>>;
}

interface NativeReader {
  new (): BarcodeReader;
  getSupportedFormats?: () => Promise<string[]>;
}

/** Labels carry one of these. A browser can offer a reader that knows neither. */
const NEEDED = ["qr_code", "code_128"];

async function nativeReader(): Promise<BarcodeReader | undefined> {
  const Native = (globalThis as { BarcodeDetector?: NativeReader }).BarcodeDetector;
  if (!Native) return undefined;
  try {
    const formats = (await Native.getSupportedFormats?.()) ?? [];
    return NEEDED.every((f) => formats.includes(f)) ? new Native() : undefined;
  } catch {
    return undefined;
  }
}

async function bundledReader(): Promise<BarcodeReader> {
  const { BarcodeDetector, prepareZXingModule } = await import("barcode-detector/ponyfill");
  // Served with the portal: the package would otherwise fetch it from a public CDN.
  const wasm = new URL("zxing-wasm/reader/zxing_reader.wasm", import.meta.url).href;
  // Waits for the download, so a failure is reported instead of never reading a code.
  await prepareZXingModule({ overrides: { locateFile: () => wasm }, fireImmediately: true });
  return new BarcodeDetector();
}

/** Rejects when no reader can be loaded. */
export async function loadBarcodeReader(bundled: () => Promise<BarcodeReader> = bundledReader): Promise<BarcodeReader> {
  return (await nativeReader()) ?? bundled();
}

export const hasCamera = () => typeof navigator !== "undefined" && !!navigator.mediaDevices?.getUserMedia;

/** The back camera where there is one, sharp enough for the thin bars of a printed label. */
export const CAMERA: MediaStreamConstraints = {
  video: { facingMode: "environment", width: { ideal: 1280 }, height: { ideal: 720 } },
  audio: false,
};
