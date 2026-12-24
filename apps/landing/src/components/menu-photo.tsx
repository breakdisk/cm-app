"use client";
/**
 * A dish's photo. Its own client component because only a browser can notice
 * that a photo failed to load, and the menu around it is made on the server.
 */
import { useState } from "react";

export function MenuPhoto({ src }: { src: string }) {
  const [broken, setBroken] = useState(false);
  // A broken photo must not leave a torn icon on a menu. If the object is
  // missing, the row simply reads as text.
  if (broken) return null;
  return (
    /* The photo route streams bytes from object storage on a different origin,
       which next/image cannot optimise without a remotePatterns entry per
       tenant. */
    // eslint-disable-next-line @next/next/no-img-element
    <img
      // It can fail before this code runs, and then `onError` never fires.
      ref={(img) => {
        if (img?.complete && img.naturalWidth === 0) setBroken(true);
      }}
      src={src}
      alt=""
      loading="lazy"
      className="h-14 w-14 shrink-0 rounded-lg object-cover"
      onError={() => setBroken(true)}
    />
  );
}
