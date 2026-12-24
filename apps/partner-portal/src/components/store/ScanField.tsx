"use client";
/**
 * Where a parcel number comes in: typed, from a hand scanner (which types and
 * presses Enter), or from the camera.
 */
import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { Camera, CameraOff, Keyboard } from "lucide-react";
import { CAMERA, hasCamera, loadBarcodeReader } from "@/lib/store/barcode-reader";
import { createHoldFilter } from "@/lib/store/hold-filter";
import { Button, FIELD } from "./ui";

/** Tracking numbers are upper case; a longer value is not one. */
const toAwb = (raw: string) => raw.trim().toUpperCase().slice(0, 64);

export function ScanField({ label, onScan }: { label: string; onScan: (awb: string) => void }) {
  const t = useTranslations("store.scan");
  const [value, setValue] = useState("");
  const [canUseCamera, setCanUseCamera] = useState(false);
  const [camera, setCamera] = useState(false);
  const [cameraFailed, setCameraFailed] = useState(false);
  const [typing, setTyping] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const onScanRef = useRef(onScan);
  onScanRef.current = onScan;

  const focusField = useCallback(() => inputRef.current?.focus({ preventScroll: true }), []);

  useEffect(() => {
    setCanUseCamera(hasCamera());
    focusField();
  }, [focusField]);

  // The camera stops when the screen is left or the page is hidden.
  useEffect(() => {
    const hide = () => { if (document.visibilityState === "hidden") setCamera(false); };
    document.addEventListener("visibilitychange", hide);
    return () => document.removeEventListener("visibilitychange", hide);
  }, []);

  useEffect(() => {
    if (!camera) return;
    let stopped = false;
    let stream: MediaStream | null = null;
    let timer: ReturnType<typeof setTimeout>;
    const counts = createHoldFilter();

    (async () => {
      try {
        const reader = await loadBarcodeReader();
        if (stopped) return;
        stream = await navigator.mediaDevices.getUserMedia(CAMERA);
        const video = videoRef.current;
        if (stopped || !video) return stream.getTracks().forEach((track) => track.stop());
        video.srcObject = stream;
        await video.play();

        const look = async () => {
          try {
            for (const found of await reader.detect(video)) {
              const awb = toAwb(found.rawValue);
              if (!stopped && awb && counts(awb, Date.now())) onScanRef.current(awb);
            }
          } catch {
            // A frame that cannot be read; the next one may.
          }
          if (!stopped) timer = setTimeout(look, 200);
        };
        void look();
      } catch {
        if (!stopped) {
          setCameraFailed(true);
          setCamera(false);
        }
      }
    })();

    return () => {
      stopped = true;
      clearTimeout(timer);
      stream?.getTracks().forEach((track) => track.stop());
    };
  }, [camera]);

  function submit(e: FormEvent) {
    e.preventDefault();
    const awb = toAwb(value);
    setValue("");
    focusField();
    if (awb) onScan(awb);
  }

  function useKeyboard() {
    setTyping(true);
    // The keyboard only opens on a fresh focus.
    inputRef.current?.blur();
    setTimeout(focusField, 0);
  }

  return (
    <div>
      <form onSubmit={submit} className="flex items-end gap-2">
        <label className="min-w-0 flex-1">
          <span className="mb-1 block text-sm font-medium text-white">{label}</span>
          <input
            ref={inputRef}
            value={value}
            onChange={(e) => setValue(e.target.value)}
            // Where the camera is used, the phone keyboard waits to be asked for.
            inputMode={canUseCamera && !typing ? "none" : "text"}
            autoComplete="off"
            autoCapitalize="characters"
            autoCorrect="off"
            spellCheck={false}
            enterKeyHint="send"
            maxLength={64}
            dir="ltr"
            placeholder={t("placeholder")}
            className={`${FIELD} font-mono`}
          />
        </label>
        <Button type="submit" tone="primary" className="min-h-[48px]">{t("submit")}</Button>
      </form>

      {canUseCamera && (
        <div className="mt-2 flex flex-wrap gap-2">
          <Button onClick={() => { setCameraFailed(false); setCamera((on) => !on); focusField(); }} aria-pressed={camera}>
            {camera ? <CameraOff className="h-4 w-4" aria-hidden="true" /> : <Camera className="h-4 w-4" aria-hidden="true" />}
            {camera ? t("stopCamera") : t("useCamera")}
          </Button>
          {!typing && (
            <Button onClick={useKeyboard}>
              <Keyboard className="h-4 w-4" aria-hidden="true" />
              {t("useKeyboard")}
            </Button>
          )}
        </div>
      )}
      {cameraFailed && <p role="alert" className="mt-2 text-sm text-amber-signal">{t("cameraFailed")}</p>}
      {camera && (
        <video ref={videoRef} muted playsInline aria-label={t("preview")} className="mt-2 max-h-56 w-full rounded-lg bg-black object-cover" />
      )}
    </div>
  );
}
