import { useEffect, useState } from "react";
import type { FsEntry } from "../types/cloud";
import { localCover } from "./store";

export async function thumbnail(file: File): Promise<Blob> {
  if (!/^image\/(png|jpe?g|webp|avif)$/i.test(file.type) || file.size > 20 * 1024 * 1024) {
    throw new Error("请选择 20 MB 以内的 JPG、PNG、WebP 或 AVIF 图片");
  }
  const url = URL.createObjectURL(file);
  try {
    const img = new Image();
    img.src = url;
    await img.decode();
    const scale = Math.min(1, 960 / Math.max(img.naturalWidth, img.naturalHeight));
    const canvas = document.createElement("canvas");
    canvas.width = Math.max(1, Math.round(img.naturalWidth * scale));
    canvas.height = Math.max(1, Math.round(img.naturalHeight * scale));
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("无法生成封面");
    ctx.fillStyle = "white";
    ctx.fillRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
    return await new Promise<Blob>((resolve, reject) => {
      canvas.toBlob(blob => blob ? resolve(blob) : reject(new Error("无法生成封面")), "image/jpeg", 0.86);
    });
  } finally {
    URL.revokeObjectURL(url);
  }
}

export function useCustomCover(entry: Pick<FsEntry, "drive_kind" | "full_path" | "size">) {
  const key = JSON.stringify([entry.drive_kind, entry.full_path, entry.size]);
  const [image, setImage] = useState<{ key: string; url: string }>();
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    let live = true;
    let url = "";
    void localCover(key).then(blob => {
      if (!live) return;
      if (blob) url = URL.createObjectURL(blob);
      setImage({ key, url });
    }).catch(() => { if (live) setImage(undefined); });
    return () => {
      live = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [key, revision]);
  async function save(file: File | null) {
    const blob = file ? await thumbnail(file) : null;
    await localCover(key, blob);
    setRevision(v => v + 1);
  }
  return { url: image?.key === key ? image.url : "", save };
}
