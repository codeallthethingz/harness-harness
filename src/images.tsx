import { useEffect, useRef, useState, type ClipboardEvent, type RefObject } from "react";
import { invoke } from "./transport";
import { ImageIcon } from "./icons";

// Images added to a message (ImageField): each is saved on the Mac as soon as it is added (attachments.rs), and
// the message ends with the saved files' paths, one per line, which Claude Code reads as images.
const MAX_IMAGE = 10 * 1024 * 1024;
const MAX_IMAGES = 6;
// What Claude Code reads; anything else that the browser can show (HEIC from an iPhone) is redrawn as JPEG.
const SENDABLE = ["image/png", "image/jpeg", "image/gif", "image/webp"];
// A redrawn image's longest side; Claude scales larger images down to about this anyway.
const MAX_SIDE = 2048;
type Image = { id: number; name: string; url?: string; path?: string; error?: string };
let imageIds = 0;

const withImages = (text: string, images: Image[]) =>
  [text, ...images.flatMap((i) => (i.path ? [i.path] : []))].filter(Boolean).join("\n\n");

const saveImage = async (blob: Blob) => invoke<string>("save_attachment", new Uint8Array(await blob.arrayBuffer()));

async function sendableImage(file: File): Promise<Blob> {
  if (SENDABLE.includes(file.type) && file.size <= MAX_IMAGE) return file;
  if (file.type && !file.type.startsWith("image/")) throw "This file is not an image. Add a PNG, JPEG, GIF, WebP or HEIC image.";
  const url = URL.createObjectURL(file);
  try {
    const img = new Image();
    img.src = url;
    await img.decode().catch(() => {
      throw file.size > MAX_IMAGE ? "This image is larger than 10 MB." : "This image's format cannot be read here. Add a PNG, JPEG, GIF or WebP image.";
    });
    const scale = Math.min(1, MAX_SIDE / Math.max(img.naturalWidth, img.naturalHeight));
    const canvas = document.createElement("canvas");
    canvas.width = Math.round(img.naturalWidth * scale);
    canvas.height = Math.round(img.naturalHeight * scale);
    canvas.getContext("2d")!.drawImage(img, 0, 0, canvas.width, canvas.height);
    const blob = await new Promise<Blob | null>((r) => canvas.toBlob(r, "image/jpeg", 0.85));
    if (!blob || blob.size > MAX_IMAGE) throw "This image is larger than 10 MB.";
    return blob;
  } finally {
    URL.revokeObjectURL(url);
  }
}

// Null when every file fits in the room left; otherwise what was left out.
const describeOverLimit = (count: number, room: number) =>
  count > room ? `A message can carry at most ${MAX_IMAGES} images${room > 0 ? `; only the first ${room} were added` : ""}.` : null;

// Shows the image as soon as it can be drawn, then reports its saved path, or why it could not be added.
function uploadImage(file: File, patchImage: (change: Partial<Image>) => void) {
  sendableImage(file)
    .then(async (blob) => {
      patchImage({ url: URL.createObjectURL(blob) });
      patchImage({ path: await saveImage(blob) });
    })
    .catch((e) => patchImage({ error: String(e) }));
}

const revokePreviews = (images: Image[]) => images.forEach((i) => i.url && URL.revokeObjectURL(i.url));

function useImages(box: RefObject<HTMLTextAreaElement | null>) {
  const [images, setImages] = useState<Image[]>([]);
  const [note, setNote] = useState<string | null>(null);
  const update = (id: number, change: Partial<Image>) => setImages((list) => list.map((i) => (i.id === id ? { ...i, ...change } : i)));
  function add(files: File[]) {
    box.current?.focus();
    const room = MAX_IMAGES - images.length;
    setNote(describeOverLimit(files.length, room));
    for (const file of files.slice(0, Math.max(room, 0))) {
      const id = ++imageIds;
      setImages((list) => [...list, { id, name: file.name || "Pasted image" }]);
      uploadImage(file, (change) => update(id, change));
    }
  }
  function remove(id: number) {
    const url = images.find((i) => i.id === id)?.url;
    if (url) URL.revokeObjectURL(url);
    setImages((list) => list.filter((i) => i.id !== id));
    setNote(null);
  }
  // Images pasted from the clipboard; text pastes as usual.
  function onPaste(e: ClipboardEvent) {
    const files = [...e.clipboardData.files].filter((f) => f.type.startsWith("image/"));
    if (!files.length) return;
    e.preventDefault();
    add(files);
  }
  return {
    images,
    note,
    add,
    remove,
    onPaste,
    uploading: images.some((i) => !i.path && !i.error),
    ready: images.some((i) => i.path),
    clear: () => (revokePreviews(images), setImages([]), setNote(null)),
  };
}

// An image that opens full-window on click, fit to the window; a click on it switches to its original size and back
// when it is larger than shown. A click outside it, the X or Escape closes it.
function ZoomImage({ src, alt, className, loading }: { src: string; alt?: string; className?: string; loading?: "lazy" }) {
  const [open, setOpen] = useState(false);
  const [full, setFull] = useState(false);
  const [canZoom, setCanZoom] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    if (open) dialog.current?.showModal();
  }, [open]);
  return (
    <>
      <button type="button" className="zoom-open" aria-label="Show image full size" onClick={() => setOpen(true)}>
        <img className={className} src={src} alt={alt} loading={loading} />
      </button>
      {open && (
        <dialog ref={dialog} className={full ? "zoom full" : "zoom"} aria-label={alt} onClose={() => (setOpen(false), setFull(false))} onClick={(e) => e.target === e.currentTarget && dialog.current?.close()}>
          <img
            src={src}
            alt={alt}
            className={canZoom ? "can-zoom" : undefined}
            onLoad={(e) => setCanZoom(e.currentTarget.naturalWidth > e.currentTarget.width || e.currentTarget.naturalHeight > e.currentTarget.height)}
            onClick={(e) => (e.stopPropagation(), canZoom && setFull((f) => !f))}
          />
          <button type="button" className="zoom-close" aria-label="Close" onClick={() => dialog.current?.close()}>
            ×
          </button>
        </dialog>
      )}
    </>
  );
}

// The images added to a message, above its field; AddImageButton adds them.
function ImageField({ state, disabled }: { state: ReturnType<typeof useImages>; disabled?: boolean }) {
  if (!state.images.length && !state.note) return null;
  return (
    <div className="images">
      {state.images.map((i, n) => (
        <div key={i.id} className="image">
          {i.url && !i.error ? <ZoomImage src={i.url} alt={`Image ${n + 1}: ${i.name}`} /> : <span className="image-empty" role="img" aria-label={`Image ${n + 1}: ${i.name}`} />}
          <span className={i.error ? "error" : "muted"} role={i.error ? "alert" : undefined}>
            {i.error ? `Not added: ${i.error}` : i.path ? "Ready" : "Uploading…"}
          </span>
          <button type="button" aria-label={`Remove image ${n + 1}`} disabled={disabled} onClick={() => state.remove(i.id)}>
            Remove
          </button>
        </div>
      ))}
      {state.note && (
        <p className="error" role="alert">
          {state.note}
        </p>
      )}
    </div>
  );
}

// A picture icon: below a multi-line box, or at the left of a one-row field.
function AddImageButton({ state, disabled }: { state: ReturnType<typeof useImages>; disabled?: boolean }) {
  const input = useRef<HTMLInputElement>(null);
  return (
    <>
      <input
        ref={input}
        type="file"
        accept="image/*"
        multiple
        hidden
        onChange={(e) => {
          state.add([...(e.target.files ?? [])]);
          e.target.value = "";
        }}
      />
      <button
        type="button"
        className="close add-image"
        aria-label="Add image"
        title="Add image"
        disabled={disabled || state.images.length >= MAX_IMAGES}
        onClick={() => input.current?.click()}
      >
        <ImageIcon />
      </button>
    </>
  );
}

export { AddImageButton, ImageField, MAX_IMAGES, saveImage, sendableImage, useImages, withImages, ZoomImage };
