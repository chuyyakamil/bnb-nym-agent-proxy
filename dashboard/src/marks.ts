import { h, svg } from "./dom.ts";
import { ROUTE_NAMES, type Route } from "./model.ts";

const line = (x1: number, x2: number, extra: Record<string, string | number> = {}) =>
  svg("line", { x1, x2, y1: 7, y2: 7, ...extra });

export function glyph(route: Route): SVGElement {
  const parts: Node[] = [];
  if (route === "mixnet") {
    parts.push(line(0, 26), ...[7, 19].map((cx) => svg("circle", { cx, cy: 7, r: 3.5 })));
  } else if (route === "clearnet") {
    parts.push(line(0, 24), svg("path", { d: "M19 2l6 5-6 5", fill: "none" }));
  } else if (route === "blocked") {
    parts.push(line(0, 14), line(17, 17, { y1: 1, y2: 13, "stroke-width": 4 }));
  } else {
    parts.push(line(0, 26, { "stroke-dasharray": "4 3" }));
  }
  return svg("svg", { class: `glyph ${route}`, viewBox: "0 0 26 14", width: 26, height: 14, "aria-hidden": "true" }, ...parts);
}

export const routeMark = (route: Route, label = ROUTE_NAMES[route]): HTMLElement =>
  h("span", { class: "route" }, glyph(route), label);

export function resultMark(passed: boolean | null): HTMLElement {
  const d = passed === null ? "M3 7h8" : passed ? "M2 7.5l3.5 3.5L12 3.5" : "M3 3l8 8M11 3l-8 8";
  const word = passed === null ? "Not run" : passed ? "Passed" : "Failed";
  return h(
    "span",
    { class: `result ${passed === false ? "failed" : ""}` },
    svg("svg", { viewBox: "0 0 14 14", width: 14, height: 14, "aria-hidden": "true" }, svg("path", { d, fill: "none" })),
    word,
  );
}
