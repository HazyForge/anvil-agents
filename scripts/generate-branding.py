#!/usr/bin/env python3
"""Export the canonical Anvil Agents blue Swept Crest icon to every supported platform."""

from pathlib import Path
from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "assets/branding/anvil-agents-master.png"

DESKTOP_ICONS = ROOT / "apps/anvil-desktop/src-tauri/icons"
DESKTOP_SRC_ASSETS = ROOT / "apps/anvil-desktop/src/assets"
IOS_APPICON = (
    ROOT
    / "apps/anvil-mobile-ios/Sources/AnvilMobileApp/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png"
)
STUDIO_PUBLIC = ROOT / "apps/excalidraw-bridge/public"


def save_resized(image: Image.Image, destination: Path, size: int, mode: str = "RGBA") -> None:
    destination.parent.mkdir(parents=True, exist_ok=True)
    out = image.convert(mode).resize((size, size), Image.Resampling.LANCZOS)
    out.save(destination, optimize=True)


def make_tray_icon(base_rgba: Image.Image, badge_color=None, dim: bool = False) -> Image.Image:
    im = base_rgba.resize((64, 64), Image.Resampling.LANCZOS).copy()
    if dim:
        px = im.load()
        for y in range(im.height):
            for x in range(im.width):
                r, g, b, a = px[x, y]
                px[x, y] = (int(r * 0.52), int(g * 0.52), int(b * 0.56), a)
    if badge_color is not None:
        draw = ImageDraw.Draw(im)
        draw.ellipse((38, 2, 62, 26), fill=(7, 12, 16, 255))
        draw.ellipse((42, 6, 58, 22), fill=badge_color)
    return im.resize((32, 32), Image.Resampling.LANCZOS)


def main() -> None:
    with Image.open(SOURCE) as src_file:
        source_rgb = src_file.convert("RGB")
    if source_rgb.width != source_rgb.height:
        raise ValueError("anvil-agents-master.png must be square")

    source_rgba = source_rgb.convert("RGBA")

    # Canonical 1024x1024 branding export & iOS opaque RGB AppIcon
    save_resized(source_rgb, ROOT / "assets/branding/anvil-agents-icon.png", 1024, mode="RGB")
    save_resized(source_rgb, IOS_APPICON, 1024, mode="RGB")

    # Desktop Tauri icons (Windows + Linux)
    save_resized(source_rgba, DESKTOP_ICONS / "32x32.png", 32, mode="RGBA")
    save_resized(source_rgba, DESKTOP_ICONS / "128x128.png", 128, mode="RGBA")
    save_resized(source_rgba, DESKTOP_ICONS / "128x128@2x.png", 256, mode="RGBA")
    save_resized(source_rgba, DESKTOP_ICONS / "icon.png", 512, mode="RGBA")
    source_rgba.save(
        DESKTOP_ICONS / "icon.ico",
        format="ICO",
        sizes=[(s, s) for s in (16, 24, 32, 48, 64, 128, 256)],
    )

    # Dynamic desktop status tray icons (HazyForge cyan active, amber attention, crimson offline)
    make_tray_icon(source_rgba).save(DESKTOP_ICONS / "tray-online.png", optimize=True)
    make_tray_icon(source_rgba, badge_color=(80, 216, 250, 255)).save(
        DESKTOP_ICONS / "tray-active.png", optimize=True
    )
    make_tray_icon(source_rgba, badge_color=(245, 193, 75, 255)).save(
        DESKTOP_ICONS / "tray-attention.png", optimize=True
    )
    make_tray_icon(source_rgba, badge_color=(255, 107, 120, 255), dim=True).save(
        DESKTOP_ICONS / "tray-offline.png", optimize=True
    )

    # Embedded Desktop UI brand mark (128x128 for crisp retina rendering at 26px-48px)
    save_resized(source_rgba, DESKTOP_SRC_ASSETS / "anvil-mark.png", 128, mode="RGBA")

    # Studio web favicons
    save_resized(source_rgba, STUDIO_PUBLIC / "favicon.png", 64, mode="RGBA")
    save_resized(source_rgba, STUDIO_PUBLIC / "icon-192.png", 192, mode="RGBA")

    print(f"Exported Anvil Agents branding from {SOURCE.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
