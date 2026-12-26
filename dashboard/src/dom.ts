type Child = Node | string | null | false | undefined;
type Props = Record<string, string | number | boolean | null | undefined | ((e: Event) => void)>;

// Strings always become text nodes; nothing in this app parses HTML.
export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props?: Props | null,
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props ?? {})) {
    if (typeof v === "function") el.addEventListener(k, v);
    else if (v != null && v !== false) el.setAttribute(k, v === true ? "" : String(v));
  }
  add(el, children);
  return el;
}

export function add(el: Element, children: Child[]): void {
  for (const c of children) if (c != null && c !== false) el.append(c);
}

const SVG = "http://www.w3.org/2000/svg";
export function svg(tag: string, attrs: Record<string, string | number>, ...children: Node[]): SVGElement {
  const el = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, String(v));
  el.append(...children);
  return el;
}

// Lines break between arguments only, never at a hyphen inside a file name.
export function command(text: string): HTMLElement {
  const el = h("code");
  text.split(/( |\n)/).forEach((part) => el.append(part === "\n" ? h("br") : part === " " ? " " : h("span", null, part)));
  return el;
}
