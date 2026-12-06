// Copies text; false if the browser refused. `inside` is where the fallback's hidden text box goes: in a modal dialog
// nothing outside it can take focus, so pass the dialog.
export async function copyText(text: string, inside: HTMLElement) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    // A phone on the plain-HTTP address has no navigator.clipboard; the older copy command works on a selection, here
    // of a hidden text box.
    const focused = document.activeElement as HTMLElement | null;
    const area = document.createElement("textarea");
    area.value = text;
    area.readOnly = true; // no keyboard on a phone
    area.style.cssText = "position: fixed; left: -9999px";
    inside.append(area);
    area.select();
    area.setSelectionRange(0, text.length); // iOS ignores select() on a read-only box
    const ok = document.execCommand("copy");
    area.remove();
    focused?.focus();
    return ok;
  }
}
