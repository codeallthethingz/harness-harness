import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { invoke, shown } from "./transport";
import { copyText } from "./clipboard";
import { CopyIcon } from "./CopyIcon";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeRaw from "rehype-raw";
import rehypeSanitize from "rehype-sanitize";
import { createLowlight, common } from "lowlight";
import { toJsxRuntime } from "hast-util-to-jsx-runtime";
import { Fragment, jsx, jsxs } from "react/jsx-runtime";
import { openLink } from "./util";
import { ZoomImage } from "./images";

// Files and transcripts keep raw HTML as text (react-markdown's default without rehype-raw). A pull
// request description renders its HTML through rehype-sanitize's GitHub allow-list. An image shows
// as its alt text so nothing remote loads (a description's images: see PrImage), and only http(s) links do anything, opening
// in the default browser instead of the app window.
const MD_PLUGINS = [remarkGfm];
const MD_HTML_PLUGINS = [rehypeRaw, rehypeSanitize];

// Syntax colouring as a tree turned into React elements, so no HTML string is ever injected.
const lowlight = createLowlight(common);
const highlight = (lang: string, code: string): ReactNode =>
  toJsxRuntime(lowlight.highlight(lang, code), { Fragment, jsx, jsxs });

const MD_COMPONENTS: Components = {
  code: ({ className, children }) => {
    const lang = /language-(\S+)/.exec(className ?? "")?.[1];
    return (
      <code className={className}>
        {lang && typeof children === "string" && lowlight.registered(lang) ? highlight(lang, children) : children}
      </code>
    );
  },
  // A code block gets its own copy buttons, holding only its code.
  pre: ({ node, children }) => {
    const code = node?.children[0];
    const text = (code?.type === "element" && code.children[0]?.type === "text" ? code.children[0].value : "").replace(/\n$/, "");
    return (
      <CopyBox text={text}>
        <pre>{children}</pre>
      </CopyBox>
    );
  },
  img: ({ alt }) => <>{alt}</>,
  a: ({ href, children }) =>
    /^https?:\/\//.test(href ?? "") ? (
      <a href={href} onClick={(e) => (e.preventDefault(), openLink(href!))}>{children}</a>
    ) : (
      <>{children}</>
    ),
};

// A description's images, by folder and link, kept for the life of the page so a refresh or a return to the
// pull request shows them at once; a failure is forgotten, so the next view asks again.
const prImages = new Map<string, { image: Promise<string>; url?: string }>();

// An image in a pull request description. The Mac fetches it with `gh` (src-tauri/src/git.rs `pull_request_image`)
// and refuses anything but an image file in this repository, so the page never loads a remote address itself.
function PrImage({ cwd, src, alt }: { cwd: string; src?: string; alt?: string }) {
  const key = `${cwd}\n${src}`;
  const [shown, setShown] = useState<{ url?: string; error?: string }>(() => ({ url: prImages.get(key)?.url }));
  useEffect(() => {
    if (!src) return;
    let entry = prImages.get(key);
    if (!entry) {
      const e: { image: Promise<string>; url?: string } = { image: invoke<string>("pull_request_image", { cwd, url: src }) };
      e.image.then((url) => (e.url = url), () => prImages.delete(key));
      prImages.set(key, (entry = e));
    }
    let live = true;
    entry.image.then((url) => live && setShown({ url }), (e) => live && setShown({ error: String(e) }));
    return () => void (live = false);
  }, [cwd, src, key]);
  if (shown.url) return <ZoomImage src={shown.url} alt={alt} loading="lazy" />;
  if (!shown.error) return <>{alt}</>;
  return (
    <>
      {/^https:\/\//.test(src ?? "") ? <a href={src} onClick={(e) => (e.preventDefault(), invoke("open_url", { url: src }))}>{alt || src}</a> : alt}
      <span className="muted"> (image not shown: {shown.error})</span>
    </>
  );
}

// A sent message's images: Claude Code records each pasted one as `[Image: source: <path>]`, and a queue worker's
// prompt lists them under IMAGES_HEADING as `- <path>`. Only a file name in Harness's attachments folder counts.
const IMAGES_HEADING = "Images that come with it; Read each one:";
const ATTACHMENT_LINE = /^(?:- |\[Image: source: )?\/.*\/dev\.harness\.desktop\/attachments\/([\w-]+\.(?:png|jpg|gif|webp))\]?$/;
const splitImages = (text: string) => {
  const names: string[] = [];
  const rest = text.split("\n").filter((l) => {
    const name = ATTACHMENT_LINE.exec(l.trim())?.[1];
    if (name) names.push(name);
    return !name;
  });
  const out = rest.join("\n");
  return { text: (names.length ? out.replace(IMAGES_HEADING, "") : out).trim(), names };
};

// Saved images by file name, kept for the life of the page; a failure is forgotten, so the next view asks again.
const attachmentImages = new Map<string, Promise<string>>();

// One image sent with a message, read back from the Mac (src-tauri/src/attachments.rs `read`).
function AttachmentImage({ name }: { name: string }) {
  const [shown, setShown] = useState<{ url?: string; error?: string }>({});
  useEffect(() => {
    let image = attachmentImages.get(name);
    if (!image) {
      image = invoke<string>("read_attachment", { name });
      image.catch(() => attachmentImages.delete(name));
      attachmentImages.set(name, image);
    }
    let live = true;
    image.then((url) => live && setShown({ url }), (e) => live && setShown({ error: String(e) }));
    return () => void (live = false);
  }, [name]);
  if (shown.url) return <ZoomImage className="log-image" src={shown.url} alt="Sent image" />;
  return <span className="muted">{shown.error ? `Image not shown: ${shown.error}` : "Image"}</span>;
}

// `cwd`: the repository of a pull request whose description this is; only then are images shown.
function Markdown({ text, html, cwd }: { text: string; html?: boolean; cwd?: string }) {
  const components = useMemo<Components>(
    () => (cwd ? { ...MD_COMPONENTS, img: ({ src, alt }) => <PrImage cwd={cwd} src={typeof src === "string" ? src : undefined} alt={alt} /> } : MD_COMPONENTS),
    [cwd],
  );
  return (
    <div className="md">
      <ReactMarkdown remarkPlugins={MD_PLUGINS} rehypePlugins={html ? MD_HTML_PLUGINS : undefined} components={components}>{text}</ReactMarkdown>
    </div>
  );
}

// Copies one transcript entry or code block (its .copy-box parent); the icon turns to a tick for a second.
function CopyButton({ text, pos }: { text: string; pos: "top" | "bottom" }) {
  const [done, setDone] = useState(false);
  return (
    <button
      className={`log-copy ${pos}`}
      aria-label={done ? "Copied" : "Copy"}
      title={done ? "Copied" : "Copy"}
      onClick={async (ev) => {
        if (!(await copyText(text, ev.currentTarget.parentElement!))) return;
        setDone(true);
        setTimeout(() => setDone(false), 1000);
      }}
    >
      <CopyIcon done={done} />
    </button>
  );
}

// A box at least this tall (px) gets a second copy button at its bottom; a shorter one has them too close together.
const TALL_BOX_PX = 120;

// One transcript entry or code block with its copy buttons; `tall` follows the rendered height, which changes as the entry grows or the pane resizes.
function CopyBox({ text, children }: { text?: string | null; children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = ref.current!;
    const ro = new ResizeObserver(() => el.classList.toggle("tall", el.offsetHeight >= TALL_BOX_PX));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  return (
    <div className="copy-box" ref={ref}>
      {text != null && <CopyButton text={text} pos="top" />}
      {text != null && <CopyButton text={text} pos="bottom" />}
      {children}
    </div>
  );
}

export { AttachmentImage, CopyBox, highlight, lowlight, Markdown, splitImages };
