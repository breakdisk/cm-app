"use client";
/**
 * One place to scan from: a field that keeps focus for hand scanners and typing,
 * and the camera where the browser can read barcodes itself.
 */
import { useEffect, useRef, useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { Camera, CameraOff } from "lucide-react";
import { Field, btn, inputCls } from "./ui";

interface Detector {
  detect(source: HTMLVideoElement): Promise<Array<{ rawValue: string }>>;
}

export function ScanField({
  label, disabled, focusKey, onScan,
}: {
  label: string;
  disabled?: boolean;
  /** A change takes focus back, so a hand scanner keeps typing into the field. */
  focusKey?: string;
  onScan: (awb: string) => void;
}) {
  const t = useTranslations("stores");
  const [value, setValue] = useState("");
  const [camera, setCamera] = useState(false);
  const [canUseCamera, setCanUseCamera] = useState(false);
  const input = useRef<HTMLInputElement>(null);

  useEffect(() => setCanUseCamera("BarcodeDetector" in window), []);
  useEffect(() => {
    if (!disabled) input.current?.focus();
  }, [disabled, focusKey]);

  function take(code: string) {
    const awb = code.trim();
    if (awb && !disabled) onScan(awb);
    setValue("");
    input.current?.focus();
  }

  function submit(e: FormEvent) {
    e.preventDefault();
    take(value);
  }

  return (
    <div className="space-y-2">
      <form onSubmit={submit} className="flex flex-wrap items-end gap-2">
        <Field label={label} className="min-w-0 flex-1 basis-48">
          <input
            ref={input}
            className={`${inputCls} font-mono`}
            dir="ltr"
            value={value}
            onChange={(e) => setValue(e.target.value)}
            disabled={disabled}
            autoComplete="off"
            autoCapitalize="characters"
            spellCheck={false}
            enterKeyHint="send"
          />
        </Field>
        <button type="submit" className={btn.primary} disabled={disabled || !value.trim()}>{t("record")}</button>
        {canUseCamera && (
          <button type="button" className={btn.secondary} disabled={disabled} aria-pressed={camera} onClick={() => setCamera((c) => !c)}>
            {camera ? <CameraOff size={14} aria-hidden /> : <Camera size={14} aria-hidden />}
            {camera ? t("stopCamera") : t("useCamera")}
          </button>
        )}
      </form>
      {camera && !disabled && <CameraView onCode={(code) => { setCamera(false); take(code); }} />}
    </div>
  );
}

/** Reads one code, then is closed by the caller. The stream stops on unmount. */
function CameraView({ onCode }: { onCode: (code: string) => void }) {
  const t = useTranslations("stores");
  const video = useRef<HTMLVideoElement>(null);
  const [failed, setFailed] = useState(false);
  const latest = useRef(onCode);
  latest.current = onCode;

  useEffect(() => {
    let stopped = false;
    let stream: MediaStream | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;

    async function start() {
      stream = await navigator.mediaDevices.getUserMedia({ video: { facingMode: "environment" } });
      if (stopped) return stream.getTracks().forEach((track) => track.stop());
      const element = video.current!;
      element.srcObject = stream;
      await element.play();
      const Native = (window as unknown as { BarcodeDetector: new () => Detector }).BarcodeDetector;
      const detector = new Native();
      const read = async () => {
        if (stopped) return;
        const [found] = await detector.detect(element).catch(() => []);
        if (stopped) return;
        if (found?.rawValue) latest.current(found.rawValue);
        else timer = setTimeout(read, 250);
      };
      void read();
    }
    start().catch(() => !stopped && setFailed(true));

    return () => {
      stopped = true;
      clearTimeout(timer);
      stream?.getTracks().forEach((track) => track.stop());
    };
  }, []);

  if (failed) return <p role="alert" className="text-sm text-amber-signal">{t("cameraFailed")}</p>;
  return <video ref={video} muted playsInline aria-label={t("cameraView")} className="aspect-video w-full max-w-sm rounded-lg bg-black" />;
}
