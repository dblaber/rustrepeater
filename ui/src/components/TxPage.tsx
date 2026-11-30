/**
 * Transmit.
 *
 * `POST /api/send` is a one-line handoff to the scan loop: this page never
 * touches the radio, and the daemon's answer is the only receipt it prints.
 *
 * The one thing the old page left unsaid was *which armed channel signs*. The
 * request always omitted `channel`, so the loop took Meshtastic's single
 * `[channel]` and MeshCore's `mc_channels[0]` — a rule about file order, not a
 * choice anyone made, and the text went out under a hash the operator could only
 * guess at. So this page lists the rows the run actually armed
 * (`GET /api/config/effective` → `channels`, never `channels_file`, which is the
 * editor's half and may already hold a key the running loop has never seen),
 * names the chosen one in the request, and then compares the `channel` and
 * `channel_hash` the reply carries against what it asked for. A row whose key
 * cannot sign is listed — hidden would leave the operator wondering which row the
 * file has — but it cannot be chosen, and `key.error` says why in the daemon's
 * own words.
 *
 * Nothing here holds or displays a key: no endpoint serves one, so the hash
 * beside a name is the only channel fact this page can show.
 */
import { useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  CheckCircle2,
  Loader2,
  Power,
  Radio,
  Send,
  ShieldAlert,
  ShieldX,
} from "lucide-react";
import {
  get,
  post,
  ApiError,
  getEffective,
  postSend,
  type ChannelRow,
  type SendResult,
  type Status,
} from "../api";
import { usePoll } from "../hooks/usePoll";
import { useToken } from "../context/TokenContext";
import { formatNumber, uptime } from "../format";
import "../styles/tx.css";

type Protocol = "meshtastic" | "meshcore";

/** `POST /api/send`'s refusal codes, so each one gets an answer instead of a
 * bare conflict. Anything else keeps the daemon's own sentence. */
const REFUSALS: Record<string, string> = {
  monitor: "This is a monitor run: the scan loop refuses every transmit, so nothing left this radio.",
  no_key: "No armed row for this protocol can sign, so there is nothing to send under.",
  no_channel: "Nothing is armed for this protocol.",
};

/** Per-protocol memory as `{ meshtastic, meshcore }`, each a **name** — never a
 * key, never a hash. A name is all the picker needs to re-select a row, and it
 * is the only channel fact worth keeping in a browser. */
const TX_CHANNEL = "rustrepeater.tx.channel";

type Remembered = Partial<Record<Protocol, string>>;

function loadRemembered(): Remembered {
  try {
    const raw = localStorage.getItem(TX_CHANNEL);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null) return {};
    const out: Remembered = {};
    for (const p of ["meshtastic", "meshcore"] as const) {
      const v = (parsed as Record<string, unknown>)[p];
      if (typeof v === "string" && v.length > 0) out[p] = v;
    }
    return out;
  } catch {
    // A malformed value is the operator's own stored draft, not a fault worth a
    // page for: the protocol's default row answers instead, and says so.
    return {};
  }
}

/** The daemon resolves names with `eq_ignore_ascii_case`; so does this page. */
const sameName = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();
/** Hashes arrive as bare hex from both routes — `config_api` formats them with
 * `{:02X}`, the send reply with `{h:02x}` — so the comparison and the printing
 * both normalise the case, and the only thing left to disagree about is value. */
const sameHash = (a?: string | null, b?: string | null) =>
  !!a && !!b && a.toLowerCase() === b.toLowerCase();
/** Print a hash the same way whichever route answered it: `0x78`. */
const hex = (h?: string | null) => (h ? `0x${h.toUpperCase()}` : "no hash");

export function TxPage() {
  const { token } = useToken();
  const [protocol, setProtocol] = useState<Protocol>("meshtastic");
  const [text, setText] = useState("");
  const [sending, setSending] = useState(false);
  const [sent, setSent] = useState<SendResult | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [remembered, setRemembered] = useState<Remembered>(loadRemembered);
  /** The operator's explicit pick, once they click one. Until then the name
   * remembered from a previous visit wins, then the protocol's default row. */
  const [picked, setPicked] = useState<Remembered>({});
  const [shutdownArmed, setShutdownArmed] = useState(false);
  const [shutdownState, setShutdownState] = useState<"idle" | "sending" | "ok" | "err">("idle");

  // Two reads, both cheap and neither a radio operation: the run's status, and
  // the armed channel table for the picker. 15 s for the table because a channel
  // write needs a restart anyway — this is here to catch that restart.
  const { data: status, refresh: refreshStatus } = usePoll<Status>(
    () => get<Status>("/api/status", token),
    5000,
    [token],
  );
  const effective = usePoll(() => getEffective(token), 15000, [token]);
  const monitor = status?.monitor === true;

  const rows = useMemo<ChannelRow[]>(
    () => (effective.data?.channels ?? []).filter((c) => c.protocol === protocol),
    [effective.data, protocol],
  );
  /** Rows the loop could sign with. `key.ok` is the daemon's answer to "does this
   * decode"; the hash is shown because it is what the air sees. */
  const usable = useMemo(() => rows.filter((r) => r.key.ok), [rows]);
  const broken = useMemo(() => rows.filter((r) => !r.key.ok), [rows]);
  const wanted = picked[protocol] ?? remembered[protocol] ?? null;

  /** The row a send would name, and — when that is not the remembered one — the
   * sentence that says so. Silence there would be a page quietly sending under a
   * different hash than the last visit did. */
  const choice = useMemo(() => {
    const hit = wanted ? usable.find((r) => sameName(r.name, wanted)) : undefined;
    if (hit) return { row: hit as ChannelRow | null, note: null as string | null };
    const fallback = usable.find((r) => r.is_tx_default) ?? (usable.length === 1 ? usable[0] : null);
    if (!wanted) return { row: fallback ?? null, note: null };
    const named = rows.find((r) => sameName(r.name, wanted));
    const why = named ? (named.key.error ?? "its key does not decode") : "it is not armed";
    // Which rule produced the fallback matters: "the default row" and "the only
    // selectable row" are different facts, and the second is not stable across a
    // restart that arms another row.
    const whence = !fallback
      ? "names no row at all — nothing selectable is armed for this protocol"
      : fallback.is_tx_default
        ? `names "${fallback.name}", the row the daemon marks default`
        : `names "${fallback.name}", the only selectable row this run arms`;
    return { row: fallback ?? null, note: `The remembered row "${wanted}" was not used (${why}), so the send ${whence}.` };
  }, [wanted, usable, rows]);

  const row = choice.row;

  useEffect(() => {
    setSent(null);
    setError(null);
  }, [protocol]);

  const pick = (name: string) => {
    const next = { ...remembered, [protocol]: name };
    setPicked((p) => ({ ...p, [protocol]: name }));
    setRemembered(next);
    try {
      localStorage.setItem(TX_CHANNEL, JSON.stringify(next));
    } catch {
      /* nothing to do: the choice still stands for this visit */
    }
    setSent(null);
    setError(null);
  };

  const send = async () => {
    const t = text.trim();
    if (!t) return;
    setSending(true);
    setError(null);
    // The previous receipt describes the frame before this one. Leaving it up
    // beside a new refusal would show a green row and a red one about the same
    // click.
    setSent(null);
    try {
      // Name the row this page chose. With nothing usable loaded, send no
      // `channel` and let the loop answer with its own rule — a name we invented
      // would be a 409 that hides the real answer.
      const res = await postSend(token, {
        text: t,
        protocol,
        ...(row ? { channel: row.name } : {}),
      });
      setSent(res);
      setText("");
      void refreshStatus();
    } catch (e) {
      setError(
        e instanceof ApiError
          ? (REFUSALS[e.code ?? ""] ?? e.message)
          : e instanceof Error
            ? e.message
            : String(e),
      );
    } finally {
      setSending(false);
    }
  };

  /** What this page asked for against what the loop answered. The reply's
   * `channel`/`channel_hash` come from the **running** loop's own armed table, so
   * this is a real check and not a round trip of our own value. */
  const receipt = sent
    ? {
        asked: row?.name ?? null,
        askedHash: row?.hash ?? null,
        got: sent.channel ?? null,
        gotHash: sent.channel_hash ?? null,
        agreed:
          !!row &&
          sameName(sent.channel ?? "", row.name) &&
          sameHash(sent.channel_hash, row.hash),
      }
    : null;

  const txTotal = (status?.slots ?? []).reduce((n, s) => n + s.tx, 0);

  const shutdown = async () => {
    setShutdownState("sending");
    try {
      await post("/api/shutdown", null, token);
      setShutdownState("ok");
    } catch {
      setShutdownState("err");
      setShutdownArmed(false);
    }
  };

  return (
    <>
      <div className="page-head">
        <div>
          <h1>Transmit</h1>
          <div className="sub">Park a one-shot on the egress queue — the scan loop transmits it between dwells.</div>
        </div>
      </div>

      <div className="two-col">
        <div className="card pad">
          <h2 className="txp-h">Send a message</h2>
          <div className="txp-pick" role="group" aria-label="Airframe">
            <button
              type="button"
              className={`btn sm ghost${protocol === "meshtastic" ? " on" : ""}`}
              aria-pressed={protocol === "meshtastic"}
              onClick={() => setProtocol("meshtastic")}
            >
              Meshtastic (LongFast)
            </button>
            <button
              type="button"
              className={`btn sm ghost${protocol === "meshcore" ? " on" : ""}`}
              aria-pressed={protocol === "meshcore"}
              onClick={() => setProtocol("meshcore")}
            >
              MeshCore (standard preset)
            </button>
          </div>

          <label className="field" style={{ marginTop: 12 }} htmlFor="tx-text">
            Text
          </label>
          <textarea
            id="tx-text"
            className="textarea"
            style={{ minHeight: 90 }}
            placeholder="Message to put on the air…"
            value={text}
            onChange={(e) => {
              setText(e.target.value);
              setSent(null);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void send();
            }}
            maxLength={200}
          />
          <div className="n" style={{ marginTop: 6 }}>
            {formatNumber(text.length)} / 200 characters. Longer text is fragmented by the
            daemon; <span className="mono">⌘/Ctrl + Enter</span> sends.
          </div>

          <div className="txp-block">
            <div className="hist-label" id="tx-channel-label">
              Signs with
            </div>

            {effective.error && !effective.data ? (
              <p className="txp-why">
                <ShieldX size={14} aria-hidden="true" />
                <span>
                  The armed channel table could not be read ({effective.error.message}), so
                  this page cannot show which row signs. The request names no channel and the
                  daemon answers with the row it chose.
                </span>
              </p>
            ) : rows.length === 0 ? (
              <p className="txp-why">
                <ShieldX size={14} aria-hidden="true" />
                <span>
                  <b>Nothing is armed for {protocol}.</b> A send is refused until the file has
                  a row for this protocol (<code>{protocol === "meshtastic" ? "[channel]" : "[[mc_channels]]"}</code>),
                  which the <span className="mono">Channels</span> page writes.
                </span>
              </p>
            ) : (
              <>
                <div className="txp-list" role="radiogroup" aria-labelledby="tx-channel-label">
                  {rows.map((r) => {
                    const selected = !!row && row.index === r.index;
                    return (
                      <label
                        key={`${r.protocol}-${r.index}`}
                        className={`txp-row${selected ? " on" : ""}${r.key.ok ? "" : " off"}`}
                      >
                        <input
                          type="radio"
                          name="tx-channel"
                          value={r.name}
                          checked={selected}
                          disabled={!r.key.ok}
                          onChange={() => pick(r.name)}
                        />
                        <span className="txp-main">
                          <span className="txp-name">{r.name}</span>
                          <span className="txp-hash">{hex(r.hash)}</span>
                          {r.key.ok ? null : (
                            <span className="badge red">
                              <ShieldX size={11} aria-hidden="true" /> cannot sign
                            </span>
                          )}
                          {r.is_tx_default ? <span className="badge teal">default</span> : null}
                          {r.builtin ? (
                            <span
                              className="badge teal"
                              title="Ships in Meshtastic firmware as the public LongFast channel (PSK #1, hash 0x08); it is not a [channel] row and no editor can change it."
                            >
                              firmware key
                            </span>
                          ) : null}
                        </span>
                      </label>
                    );
                  })}
                </div>

                {broken.length > 0 ? (
                  <p className="txp-why">
                    <ShieldX size={14} aria-hidden="true" />
                    <span>
                      <b>
                        {broken.map((r) => r.name).join(", ")}{" "}
                        {broken.length === 1 ? "is" : "are"} armed but not selectable:
                      </b>{" "}
                      {broken
                        .map((r) => `${r.name} — ${r.key.error ?? "the key does not decode"}`)
                        .join("; ")}
                    </span>
                  </p>
                ) : null}

                {protocol === "meshtastic" && rows.length === 1 && !rows[0].builtin ? (
                  <p className="n">
                    Meshtastic has one <code>[channel]</code>, so every send signs with it — the
                    row is listed so you can see which hash leaves, not because there is a
                    choice to make.
                  </p>
                ) : null}

                {row ? (
                  <p className="txp-keynote">
                    Signing as <b>{row.name}</b> (header hash{" "}
                    <code>{row.hash ? `0x${row.hash}` : "none"}</code>
                    {row.key.bytes ? `, ${row.key.bytes}-byte key` : ""}
                    {row.key.psk_index !== undefined && row.key.psk_index !== null
                      ? `, short PSK #${row.key.psk_index}`
                      : ""}
                    {row.key.derived ? `, key derived (${row.key.derived})` : ""}
                    {row.key.note ? ` — ${row.key.note}` : ""}
                    ). The key itself is never shown or sent by this page.
                  </p>
                ) : null}

                {choice.note ? (
                  <div className="notice warn">
                    <AlertTriangle size={16} aria-hidden="true" />
                    <span>{choice.note}</span>
                  </div>
                ) : null}

                {effective.data?.default_channel?.armed ? (
                  <details className="help-note">
                    <summary>About the published default channel</summary>
                    <p className="n">
                      {rows.some((r) => r.builtin) ? (
                        <>
                          <b>LongFast</b> (PSK #1, hash <code>0x08</code>) is firmware's
                          public channel, offered above as an explicit transmit row. The
                          unnamed default channel (hash <code>0x02</code>) stays <b>RX only</b>;
                          no other published key is an egress.
                        </>
                      ) : effective.data?.default_channel?.meshtastic?.name === "LongFast" ? (
                        <>
                          The configured <code>[channel]</code> already <b>is</b> firmware's
                          public LongFast channel (hash <code>0x08</code>), so it is the
                          transmit row above and no duplicate is listed. The unnamed default
                          channel (hash <code>0x02</code>) stays <b>RX only</b>.
                        </>
                      ) : (
                        <>
                          The published default keys are armed for <b>RX only</b>, so they are
                          not offered here: a send never leaves under a key this daemon did not
                          hold.
                        </>
                      )}
                    </p>
                  </details>
                ) : null}
              </>
            )}
          </div>

          <div className="txp-block">
            <button
              type="button"
              className="btn primary"
              disabled={!text.trim() || sending || monitor}
              onClick={() => void send()}
            >
              {sending ? <Loader2 size={15} className="spin" /> : <Send size={15} />}
              {sending ? "Queuing…" : "Transmit"}
            </button>
            {!row ? (
              <p className="txp-cantsend n">
                <ShieldAlert size={14} aria-hidden="true" />
                <span>
                  No selectable row for {protocol}: the request names no channel, and the daemon
                  answers whether it has anything to sign with.
                </span>
              </p>
            ) : null}
          </div>

          {monitor ? (
            <div className="notice warn" style={{ marginTop: 12 }}>
              <Radio size={16} />
              <span>This is a <b>monitor run</b> (RX only) — TX is disabled and the server refuses it with <code>409</code>.</span>
            </div>
          ) : null}

          {error ? (
            <div className="notice err" style={{ marginTop: 12 }} role="status">
              <AlertTriangle size={16} />
              <div>
                <b>The daemon refused the send.</b>
                <p className="txp-err-text">{error}</p>
              </div>
            </div>
          ) : null}

          {receipt ? (
            <div
              className={`notice ${receipt.agreed ? "ok" : "warn"}`}
              style={{ marginTop: 12 }}
              role="status"
              aria-live="polite"
            >
              {receipt.agreed ? <CheckCircle2 size={16} /> : <AlertTriangle size={16} />}
              <div>
                <b>
                  {receipt.got === null
                    ? `Queued for ${protocol} — the loop named no channel`
                    : receipt.agreed
                      ? `Queued on the ${protocol} air as "${receipt.got}"`
                      : `Queued for ${protocol} under a different channel than this page named`}
                </b>
                <dl className="txp-receipt">
                  <dt>this page named</dt>
                  <dd>
                    {receipt.asked
                      ? `${receipt.asked} · ${receipt.askedHash ? `0x${receipt.askedHash}` : "no hash"}`
                      : "nothing — the loop picks its own row"}
                  </dd>
                  <dt>the reply says</dt>
                  <dd>
                    {receipt.got ?? "no channel"} ·{" "}
                    {receipt.gotHash ? `0x${receipt.gotHash}` : "no hash"}
                  </dd>
                </dl>
                {receipt.got === null ? (
                  <p className="n">
                    The reply carries no channel and no hash: the running loop holds an empty
                    armed table for this protocol, so a request naming any row would have been
                    refused.
                  </p>
                ) : !receipt.agreed ? (
                  <p className="n">
                    The loop resolved the name against <b>its own</b> armed table — the one the
                    running scan loop holds. A channel write is a file write, so until a restart
                    the file and the loop can disagree. The frame goes out under the hash the
                    reply names.
                  </p>
                ) : null}
                <p className="n">
                  Queued is not transmitted: the queue drains between dwells and a rebroadcast
                  delay can hold it a second or more. The console's TX lamp is the receipt.
                </p>
              </div>
            </div>
          ) : null}
        </div>

        <div style={{ display: "grid", gap: 16, alignContent: "start" }}>
          <div className="card pad">
            <div className="section-title">
              <h2>This run</h2>
              <span className="rule" />
            </div>
            <div className="chips" style={{ marginTop: 12 }}>
              <span className="chip">
                mode <b>{monitor ? "monitor (RX only)" : "relay (TX armed)"}</b>
              </span>
              <span className="chip">
                uptime <b>{status ? uptime(status.started, status.now ?? Math.floor(Date.now() / 1000)) : "—"}</b>
              </span>
              <span className="chip">
                transmits <b>{formatNumber(txTotal)}</b>
              </span>
              <span className="chip">
                tx errors <b>{formatNumber(status?.stats.tx_err ?? 0)}</b>
              </span>
            </div>
            <p className="n" style={{ marginTop: 10 }}>
              Counters are this run's totals, summed over the plan's slots, read from a snapshot
              the scan loop takes — a send you just queued may not be counted yet.
            </p>
          </div>

          <div className="card pad" style={{ borderColor: "rgba(255,107,107,0.28)" }}>
            <h2 className="txp-h danger">Shutdown</h2>
            <p className="n" style={{ marginTop: 0 }}>
              Stops the scan loop cooperatively — the final state flush still happens, then the daemon exits and this page goes offline.
            </p>
            {shutdownState === "ok" ? (
              <div className="notice ok"><CheckCircle2 size={16} /><span>Shutdown requested — the run is ending.</span></div>
            ) : shutdownState === "sending" ? (
              <div className="notice">Awaiting the daemon…</div>
            ) : shutdownState === "err" ? (
              <div className="notice err"><AlertTriangle size={16} /><span>Shutdown was refused or the daemon is unreachable.</span></div>
            ) : !shutdownArmed ? (
              <button type="button" className="btn danger" onClick={() => setShutdownArmed(true)}>
                <Power size={15} />
                Shut down the daemon
              </button>
            ) : (
              <div style={{ display: "flex", gap: 10, alignItems: "center" }}>
                <button type="button" className="btn danger" onClick={() => void shutdown()}>
                  <Power size={15} />
                  Confirm shutdown
                </button>
                <button type="button" className="btn ghost" onClick={() => setShutdownArmed(false)}>
                  Cancel
                </button>
              </div>
            )}
          </div>
        </div>
      </div>
    </>
  );
}
