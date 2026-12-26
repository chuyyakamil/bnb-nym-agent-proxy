export interface Payments {
  vault: string;
  transactions: { hash: string; note: string | null }[];
}

/** Throws on anything malformed, so a typo stops the build. */
export function parsePayments(raw: unknown): Payments {
  const o = raw as { chain_id?: unknown; vault?: unknown; transactions?: unknown } | null;
  if (o?.chain_id !== 97) throw new Error("payments: chain_id must be 97, BSC testnet");
  if (typeof o.vault !== "string" || !/^0x[0-9a-fA-F]{40}$/.test(o.vault)) throw new Error("payments: vault is not an address");
  if (!Array.isArray(o.transactions)) throw new Error("payments: transactions must be a list");
  return {
    vault: o.vault,
    transactions: o.transactions.map((t: { hash?: unknown; note?: unknown } | null) => {
      if (typeof t?.hash !== "string" || !/^0x[0-9a-fA-F]{64}$/.test(t.hash)) throw new Error("payments: bad transaction hash");
      return { hash: t.hash, note: typeof t.note === "string" ? t.note : null };
    }),
  };
}
