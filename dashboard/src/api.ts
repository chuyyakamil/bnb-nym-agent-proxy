let sampleListener: (path: string) => void = () => {};
export const onSampleData = (fn: (path: string) => void): void => {
  sampleListener = fn;
};

export class NotFound extends Error {}

export async function getJson(path: string): Promise<unknown> {
  const res = await fetch(path, { cache: "no-store", signal: AbortSignal.timeout(8000) });
  if (res.headers.has("x-nymbsc-sample")) sampleListener(path);
  if (res.status === 404) throw new NotFound(path);
  if (!res.ok) throw new Error(`${path} returned ${res.status}`);
  return res.json();
}
