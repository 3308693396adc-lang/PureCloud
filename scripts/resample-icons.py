import os
import sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageOps

TARGET_SIZE = 256
SUPERSAMPLE = 4
CORNER_RATIO = 0.225


def find_raw_icon(raw_dir: Path, keywords: tuple[str, ...]) -> Path:
    candidates = sorted(p for p in raw_dir.iterdir() if p.is_file())
    for p in candidates:
        low = p.name.lower()
        if any(kw in low for kw in keywords):
            return p
    raise FileNotFoundError(f"未在 {raw_dir} 中找到匹配 {keywords} 的原图文件")


def fit_square_rgba(im: Image.Image, size: int) -> Image.Image:
    im = ImageOps.exif_transpose(im).convert("RGBA")
    w, h = im.size
    if w == size and h == size:
        return im
    scale = min(size / w, size / h)
    new_w = max(1, round(w * scale))
    new_h = max(1, round(h * scale))
    resized = im.resize((new_w, new_h), Image.Resampling.LANCZOS)
    if new_w == size and new_h == size:
        return resized
    canvas = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    offset = ((size - new_w) // 2, (size - new_h) // 2)
    canvas.paste(resized, offset, resized)
    return canvas


def build_rounded_alpha_mask(size: int, corner_ratio: float = CORNER_RATIO) -> Image.Image:
    hi = size * SUPERSAMPLE
    radius = round(hi * corner_ratio)
    mask_hi = Image.new("L", (hi, hi), 0)
    draw = ImageDraw.Draw(mask_hi)
    draw.rounded_rectangle([(0, 0), (hi - 1, hi - 1)], radius=radius, fill=255)
    return mask_hi.resize((size, size), Image.Resampling.LANCZOS)


def process_icon(src_path: Path, dst_path: Path, apply_rounded_mask: bool) -> None:
    with Image.open(src_path) as raw_im:
        orig_size = raw_im.size
        orig_mode = raw_im.mode
        out_im = fit_square_rgba(raw_im, TARGET_SIZE)
        if apply_rounded_mask:
            mask = build_rounded_alpha_mask(TARGET_SIZE)
            alpha = out_im.getchannel("A")
            # 合并已有透明度与平滑圆角遮罩
            merged = Image.composite(alpha, Image.new("L", (TARGET_SIZE, TARGET_SIZE), 0), mask)
            out_im.putalpha(merged)
        out_im.save(dst_path, format="PNG", optimize=True)

    with Image.open(dst_path) as chk:
        out_size = chk.size
        out_mode = chk.mode
    out_bytes = dst_path.stat().st_size
    in_bytes = src_path.stat().st_size
    print(
        f"[OK] {src_path.name} ({orig_size[0]}x{orig_size[1]} {orig_mode}, {in_bytes} B) "
        f"-> {dst_path} ({out_size[0]}x{out_size[1]} {out_mode}, {out_bytes} B / {out_bytes / 1024:.2f} KB)"
    )


def main() -> int:
    root = Path(__file__).resolve().parent.parent
    raw_dir = root / "assets_raw" / "icons"
    out_dir = root / "src" / "assets" / "icons"
    out_dir.mkdir(parents=True, exist_ok=True)

    specs = [
        (("aliyun", "ali"), "aliyun.png", True),
        (("quark",), "quark.png", True),
        (("gdrive", "google", "drive"), "gdrive.png", False),
        (("baidu",), "baidu.png", True),
        (("pan123", "123"), "pan123.png", True),
    ]

    # 可选：仅重采样指定输出文件（如 `python resample-icons.py baidu.png pan123.png`），避免无谓重写既有图标
    only = {arg.strip().lower() for arg in sys.argv[1:] if arg.strip()}

    for keywords, out_name, need_round in specs:
        if only and out_name.lower() not in only:
            continue
        src = find_raw_icon(raw_dir, keywords)
        dst = out_dir / out_name
        process_icon(src, dst, apply_rounded_mask=need_round)

    return 0


if __name__ == "__main__":
    sys.exit(main())
