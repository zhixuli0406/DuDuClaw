# Photo → Interactive Desktop Pet

> Drop in one photo, get a pixel-art desktop companion that wanders your screen — generated entirely on your machine, no cloud image model.

---

## What It Is

The desktop app (v1.46) turns a photo — your cat, your kid's drawing, a plush toy — into an animated always-on-top desktop pet. The whole pipeline is local: background removal, pixel-art conversion, and spritesheet baking all run inside the `duduclaw-pets` crate with zero external API calls. The pet then lives in a small transparent window, plays idle animations, wanders across the desktop on its own, and reacts to agent activity.

## Set up local background removal

On an Apple silicon Mac or Windows, choose BiRefNet or the lighter silueta model in Pet Studio. The first download includes ONNX Runtime if needed. The studio checks the files and opens the model before reporting success. Your photo stays on the computer. If the runtime is missing, choose **Repair background removal** to reuse a verified model. On Linux or an Intel Mac, use a transparent PNG with the background already removed or keep the original background.

## Generation Pipeline

```text
photo → EXIF orientation fix → background removal → RGBA cutout
      → pixel quantization → 8×11 spritesheet bake → pet pack on disk
```

1. **Background removal** (`segmentation.rs`): local ONNX inference with BiRefNet-general-lite (primary) or silueta (low-resource fallback), behind the `onnx` feature. A `PassthroughRemover` is always available — it backs the "I already cut out the background" flow and guarantees generation works with no model installed. Models live in `~/.duduclaw/models/` (shared with the GGUF store) and are downloaded on demand, never at build time. Phone photos get their EXIF `Orientation` tag applied so portraits don't arrive sideways.
2. **Pixel quantization** (`pixelate.rs`): nearest-neighbour downscale to a 64-pixel-wide canonical grid, hard alpha threshold (pixel art has hard edges), then median-cut color quantization to a 16-color palette — so the result reads as a limited-palette sprite, not a shrunk photo.
3. **Pixel sheet**. The local baker fits a cutout into 192×208 cells on a transparent 1536×2288 PNG. The nine motion rows use 6, 8, 8, 4, 5, 8, 6, 6 and 6 frames. Two more rows hold 16 clockwise directions starting at twelve o’clock. The 15 unused cells stay clear. Upper-body shifts approximate gaze from a single cutout. The runtime uses the directional cells while the pointer moves over an idle pet. Existing 9-row packs keep their own timing and skip gaze. To use the new layout, generate a new pixel pack from the original image.

Packs land in `~/.duduclaw/pets/<slug>/` with a `pet.json` manifest (a Codex Pets superset). The original photo is kept verbatim (`source.png`) so a pet can be regenerated later without re-uploading.

## Two Pet Modes

| Mode | Source | Animation |
|---|---|---|
| `procedural` | one background-removed cutout | WAAPI keyframes + a hand-rolled spring on the single image |
| `sprite` | baked 8×11 spritesheet | per-state frame stepping on a `<canvas>` with nearest-neighbour scaling |

The procedural path is the P0 flow (fast, works on any photo); the sprite path is the pixel-art flow. Both are driven by the same runtime and the same interaction state machine.

## The Window

`mascot_window.rs` builds a second Tauri window: transparent, borderless, always-on-top, skipping the taskbar, 180 logical px base size, hidden until the tray toggles it. On macOS the window's own drop shadow is disabled — a transparent decorationless window otherwise still draws a rectangular shadow outlining its bounds, which is the "box around the pet" users reported. Only the pet's own pixels remain visible.

## The Wander Engine

While idle, `PetRuntime.tsx` periodically picks a weighted-random behavior:

- **Walk left / right** — moves the *real* window across the desktop via `petMoveBy`, bouncing to the opposite direction at screen edges.
- **Rest** (sit down), **wave**, **jump** — timed in-place animations.

Any interaction or agent signal interrupts the wander instantly: every behavior re-checks the live state before acting, so a press or drag takes over mid-walk. All autonomous motion is gated on `prefers-reduced-motion`, checked at pick time so a live setting change takes effect immediately. Outside Tauri (plain browser), walks degrade to in-place animation without window movement.

## Interactions

- **Drag** — a gesture (mousedown + move past 4 px starts a native window drag), deliberately not `data-tauri-drag-region`, so a plain click still registers as a click (Tauri #9751/#9901). Release triggers a fall animation.
- **Click** — a reaction animation; 60 s without interaction and the pet dozes off.
- **Right-click** to change the pet’s size or open Pet Studio in the main window. The pet stays on the desktop. If you see the gateway picker or sign-in page, finish connecting and signing in, then choose Pet Studio again.
- **Scale** — small / standard / large (50% / 100% / 150% of the 180 px base). The host resizes the *window*; the pet tracks the viewport so scaling never grows an invisible frame.

## Agent Signals

The main desktop window sends one team signal derived from visible staff and current approvals. A decision takes priority over work. Recent blocked and completed events trigger a brief setback or review. The team signal carries only `notify`, `working`, `review`, `failed` or `idle`. It resets on disconnect or after 30 seconds without an update.

Use Pet Studio to put the built-in pixel cat or a photo pet on the desktop. The tray toggles visibility without changing your selection. Click to wave or open a pending decision, double-click to focus the dashboard, or drag to move the window. Right-click or Shift+F10 opens actions, rest and the native menu. Custom pets retain their existing click, drag and context menu behavior.

In World, select a floor or use arrow keys to walk between departments. Select a teammate to wave, invite them over or open their profile. These gestures are local. Where tasks are enabled, links show visible parent and child assignments. Search the roster by name or department. Reduced motion moves characters directly to the destination. The wardrobe previews eight animal identities with six clothing slots.

## Pet Studio

The dashboard's pet studio lists all generated packs (name, mode, active flag), lets you generate from a new photo, pick the active pet, and delete packs. Studio and overlay talk to the same thin Tauri command layer (`pet_gen.rs`); a `pet://changed` event broadcasts to all windows when the active pet switches, so the overlay re-fetches without a restart.

## Limits

| Aspect | Value |
|---|---|
| Pixel grid width | 64 px (canonical) |
| Palette | 16 colors (median-cut) |
| Spritesheet | 8 cols × 11 rows, 192×208 px cells |
| Cloud calls during generation | none |
| Background-removal models | BiRefNet-lite / silueta (optional), passthrough always |
