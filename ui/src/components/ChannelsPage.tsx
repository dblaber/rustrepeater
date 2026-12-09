import { useCallback, useEffect, useState } from "react";
import {
  AlertCircle, AlertTriangle, CheckCircle2, CircleSlash, Info, KeyRound, Pencil,
  Plus, RefreshCw, Send, ShieldCheck, Trash2, WandSparkles,
} from "lucide-react";
import {
  ApiError,
  getConfigState,
  getEffective,
  postChannel,
  type BuiltinChannel,
  type ChannelProtocol,
  type ChannelRow,
  type ChannelWrite,
  type ChannelWriteResult,
  type ConfigFileState,
  type DefaultChannel,
} from "../api";
import { useAuth } from "../context/AuthContext";
import { PageTitle } from "./PageTitle";

/**
 * `/channels` — the config's channel tables, editable: **add, rekey, rename,
 * remove**. Every one of them is the same route (`POST /api/config/channels`)
 * with a different `action`, and every one of them writes the file and answers
 * `restart_required`.
 *
 * It is a pure API consumer. It reads `GET /api/config/effective` (the rows) and
 * `GET /api/config` (`matches_running`, `source`); it never touches the radio,
 * and there is no read path that could serve a key.
 *
 * The rule the whole page is built around: **a key is write-only**. A pasted key
 * lives in the panel component's own state and nowhere else, so closing or
 * submitting the panel destroys it; it is never put in `localStorage`, never in a
 * URL, never echoed back into the DOM, and the response's `new_toml`/`diff` are
 * deliberately not rendered (see `ChannelWriteResult`). `rename` and `remove`
 * carry no secret at all — which is why their dialogs have no field that could
 * hold one.
 */

/** A row is addressed by protocol + position: `[channel]` is always index 0 and
 * `[[mc_channels]]` is file order, so the pair identifies one table entry. */
function rowKey(c: ChannelRow): string {
  return `${c.protocol}/${c.index}`;
}

function protocolLabel(p: string): string {
  if (p === "meshcore") return "MeshCore";
  if (p === "meshtastic") return "Meshtastic";
  return p;
}

/** The `[channel]` key is a PSK, a `[[mc_channels]]` key a group secret. Same
 * write, different word for it — and the word an operator pastes by. */
function keyNoun(p: ChannelProtocol): string {
  return p === "meshcore" ? "Group secret" : "PSK";
}

/** The table a protocol's channels live in, spelled the way the file spells it. */
function tableName(p: ChannelProtocol): string {
  return p === "meshcore" ? "[[mc_channels]]" : "[channel]";
}

/** The daemon's own name rules, checked here too so a bad name is answered
 * instantly instead by a 400 round-trip. */
const NAME_MAX = 64;
function nameProblem(name: string): string | null {
  if (!name) return "a name is required";
  if (name.length > NAME_MAX) return `at most ${NAME_MAX} characters (this is ${name.length})`;
  if (/[\u0000-\u001F\u007F]/.test(name)) return "no control characters";
  return null;
}

/**
 * What follows a `403 not_loopback`. The server's own sentence is quoted above
 * this line verbatim; this one only names the two ways past the gate, because a
 * refusal that says "loopback only" without saying `ssh -L` leaves the operator
 * guessing at the fix.
 */
const LOOPBACK_HINT =
  'Forward the port instead — ssh -L 8080:127.0.0.1:8080 <host> — and open this page through the forward, or set [web] key_edits = "any" in the config (it requires a credential, the admin password) and restart.';

/** Which write produced an outcome. `generate` is a `set` with `generate: true`;
 * `add` is a `set` whose name the file did not have yet. */
type WriteKind = "add" | "set" | "generate" | "rename" | "remove";

/** The one notice every action ends in: a sentence per fact, so nothing is
 * carried by the tint of the box. */
interface Outcome {
  kind: "ok" | "err";
  title: string;
  lines: string[];
  warnings: string[];
  /** Where the write landed, as mono chips — paths, never key material. */
  written: string | null;
  backup: string | null;
}

/** The rows of one protocol, in file order — the order that decides which entry
 * a send signs with once another one is gone. */
function ofProtocol(rows: ChannelRow[], p: ChannelProtocol): ChannelRow[] {
  return rows.filter((r) => r.protocol === p).sort((a, b) => a.index - b.index);
}

/** Stated in words, from the table as it now reads: an operator must not have to
 * work out which row a send uses by noticing that another one disappeared. */
function egressSentence(protocol: ChannelProtocol, after: ChannelRow[] | null): string {
  const def = ofProtocol(after ?? [], protocol).find((r) => r.is_tx_default) ?? null;
  if (!def) {
    return `No ${protocolLabel(protocol)} channel is left, so a ${protocolLabel(protocol)} send is refused until a ${tableName(protocol)} entry exists.`;
  }
  return `The default egress moved: a ${protocolLabel(protocol)} send now signs with ${def.name}${
    def.hash ? ` (hash 0x${def.hash})` : " — key unreadable"
  }.`;
}

function describeOutcome(
  res: ChannelWriteResult,
  kind: WriteKind,
  row: ChannelRow,
  after: ChannelRow[] | null,
): Outcome {
  const lines: string[] = [];
  let title: string;

  if (kind === "rename") {
    title = "Channel renamed";
    const next = res.channel?.name ?? row.name;
    lines.push(`${row.name} → ${next}. The key was not touched.`);
    if (row.protocol === "meshtastic") {
      const from = row.hash ? `0x${row.hash}` : "no readable hash";
      const to = res.channel?.hash ?? null;
      lines.push(
        to
          ? `The channel hash is name ⊕ key, so it moved: ${from} → 0x${to}. Compare 0x${to} with the hash the net itself is using — frames on ${from} stop being decrypted here.`
          : `The channel hash is name ⊕ key, so it moved from ${from}; the row above carries the new one.`,
      );
    } else {
      lines.push("MeshCore's hash derives from the secret alone, so it did not move.");
    }
  } else if (kind === "remove") {
    title = "Channel removed";
    const gone = res.removed ?? { protocol: row.protocol, name: row.name, index: row.index };
    lines.push(
      `Removed ${gone.name} (${protocolLabel(gone.protocol)}, index ${gone.index}${
        row.hash ? `, hash 0x${row.hash}` : ""
      }) from the file. Its key went with it.`,
    );
    const left = ofProtocol(after ?? [], row.protocol).length;
    lines.push(
      left > 0
        ? `${left} ${protocolLabel(row.protocol)} channel(s) left in ${tableName(row.protocol)}.`
        : `No ${protocolLabel(row.protocol)} channel is left in ${tableName(row.protocol)}.`,
    );
  } else {
    // add / set / generate — all three put a key in the file.
    const ch = res.channel ?? row;
    title = kind === "add" ? "Channel added" : kind === "generate" ? "New key generated" : "Key written";
    if (kind === "add") lines.push(`${ch.name} (${protocolLabel(ch.protocol)}) is in ${tableName(ch.protocol)} now.`);
    if (ch.hash) {
      lines.push(
        `Channel hash is now 0x${ch.hash} — compare it with the hash the net itself is using. A frame on any other hash is counted and not decrypted.`,
      );
    } else {
      lines.push(`The key that was written does not decode${ch.key?.error ? `: ${ch.key.error}` : ""} — fix it before restarting.`);
    }
    const bytes = res.bytes ?? ch.key?.bytes ?? null;
    if (bytes) {
      lines.push(`${bytes} B key ${res.generated === true ? "minted by the daemon and " : ""}written to the file.`);
    }
    // Only true when there was a working key to lose: an add had none, and a row
    // whose key did not decode had no peers decoding it.
    if (kind !== "add" && row.hash) {
      lines.push("Peers on the old key stop decoding until they adopt this one.");
    }
  }

  lines.push("Nothing is on air until restart — the scan loop keeps the config it armed with.");
  if (res.tx_default_changed === true) lines.push(egressSentence(row.protocol, after));
  if (res.note) lines.push(res.note);

  return {
    kind: "ok",
    title,
    lines,
    warnings: res.warnings ?? [],
    written: res.written ?? null,
    backup: res.backup ?? null,
  };
}

/** Which panel is open. One at a time: they all end in the same write, and two
 * open panels would mean two candidate writes on the same file. */
type Panel = { kind: "add" } | { kind: "set"; row: string } | { kind: "rename"; row: string } | null;

/** A destructive action waiting for its second click. Never the first one. */
type Pending = { row: string; action: "generate" | "remove" } | null;

export function ChannelsPage() {
  const credential = useAuth().version();

  const [rows, setRows] = useState<ChannelRow[] | null>(null);
  /** The published default keys, read from the same `effective` answer as the
   * rows. It is kept apart from them because it is not a table the editor
   * writes: `[relay] default_channel` switches it, not a channel write. */
  const [defaults, setDefaults] = useState<DefaultChannel | null>(null);
  const [file, setFile] = useState<ConfigFileState | null>(null);
  const [loadError, setLoadError] = useState<Error | null>(null);
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [panel, setPanel] = useState<Panel>(null);
  const [panelError, setPanelError] = useState<string | null>(null);
  /** The row whose write is in flight; a second one would race the same file. */
  const [busyRow, setBusyRow] = useState<string | null>(null);
  const [pending, setPending] = useState<Pending>(null);

  /**
   * Both reads, but not as one failure: the channel list is the page, while
   * `matches_running` is a banner. Returns the fresh rows so a write's notice can
   * state what the table says *now* (which row is the egress) instead of what it
   * said before the write.
   */
  const refresh = useCallback(async (): Promise<ChannelRow[] | null> => {
    const [eff, cfg] = await Promise.allSettled([getEffective(), getConfigState()]);
    let fresh: ChannelRow[] | null = null;
    if (eff.status === "fulfilled") {
      // The file's table, not the armed one: this page writes the file and
      // answers `restart_required`, so the run's rows are the ones being
      // replaced. Fall back to the armed view on a run with no file to read.
      fresh = eff.value?.channels_file ?? eff.value?.channels ?? [];
      setRows(fresh);
      setDefaults(eff.value?.default_channel ?? null);
      setLoadError(null);
    } else {
      setLoadError(eff.reason instanceof Error ? eff.reason : new Error(String(eff.reason)));
    }
    if (cfg.status === "fulfilled") setFile(cfg.value);
    return fresh;
  }, [credential]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const openPanel = useCallback((next: Exclude<Panel, null>) => {
    setPanel(next);
    setPanelError(null);
    setPending(null);
    setOutcome(null);
  }, []);

  const closePanel = useCallback(() => {
    setPanel(null);
    setPanelError(null);
  }, []);

  /** The write itself, for all five shapes of it. `body` holds the only secret
   * this page ever sees, and only when the action is a `set` with a pasted key:
   * it is a local of this call, never a piece of state. */
  const write = useCallback(
    async (row: ChannelRow, body: ChannelWrite, kind: WriteKind, fromPanel: boolean) => {
      setBusyRow(rowKey(row));
      try {
        const res = await postChannel(body);
        closePanel();
        setPending(null);
        const after = await refresh();
        setOutcome(describeOutcome(res, kind, row, after));
      } catch (e) {
        const msg = e instanceof ApiError ? e.message : (e as Error).message;
        const notLoopback = e instanceof ApiError && e.status === 403;
        const text = notLoopback ? `${msg}\n${LOOPBACK_HINT}` : msg;
        // Report a refusal where the action was taken: a bad paste or a taken
        // name is fixed in the panel that took it; a two-step confirm's refusal
        // belongs to the page notice.
        if (fromPanel) setPanelError(text);
        else setOutcome({ kind: "err", title: "Not written", lines: [text], warnings: [], written: null, backup: null });
      } finally {
        setBusyRow(null);
      }
    },
    [credential, refresh, closePanel],
  );

  const submitKey = useCallback(
    (row: ChannelRow, value: string, useAead: boolean | undefined) =>
      void write(
        row,
        { protocol: row.protocol, name: row.name, action: "set", secret_b64: value, use_aead: useAead },
        "set",
        true,
      ),
    [write],
  );

  const submitRename = useCallback(
    (row: ChannelRow, newName: string) =>
      void write(row, { protocol: row.protocol, name: row.name, action: "rename", new_name: newName }, "rename", true),
    [write],
  );

  /** Add is an upsert: the same `set`, addressed at a name the file does not
   * have yet. The row handed to `write` is a stand-in built from the panel's own
   * protocol + name, so the outcome notice has something to describe. */
  const submitAdd = useCallback(
    (body: ChannelWrite) =>
      void write(
        {
          protocol: body.protocol,
          name: body.name,
          index: -1,
          hash: null,
          key: { ok: false, error: null, bytes: null },
          is_tx_default: false,
        },
        body,
        "add",
        true,
      ),
    [write],
  );

  const runGenerate = useCallback(
    (row: ChannelRow) =>
      void write(row, { protocol: row.protocol, name: row.name, action: "set", generate: true }, "generate", false),
    [write],
  );

  const runRemove = useCallback(
    (row: ChannelRow) => void write(row, { protocol: row.protocol, name: row.name, action: "remove" }, "remove", false),
    [write],
  );

  if (loadError && !rows) {
    return (
      <div className="card pad">
        <div className="empty">
          <div className="big">⚠</div>
          <p>Could not read the channels.</p>
          <p className="n">{loadError.message}</p>
          <p className="n">The channel list comes from <code>GET /api/config/effective</code>.</p>
          <button type="button" className="btn" style={{ marginTop: 12 }} onClick={() => void refresh()}>
            <RefreshCw size={14} /> Retry
          </button>
        </div>
      </div>
    );
  }

  if (!rows) {
    return <div className="card pad"><div className="empty">Reading the channels…</div></div>;
  }

  const busy = busyRow !== null;
  const pendingRestart = file?.matches_running === false;
  const pendingRow = pending ? rows.find((r) => rowKey(r) === pending.row) ?? null : null;
  const panelRow =
    panel && panel.kind !== "add" ? rows.find((r) => rowKey(r) === panel.row) ?? null : null;

  return (
    <>
      <PageTitle
        title="Channels"
        summary="The tables this run decrypts with and signs with."
        help={
          <>
            <p>
              Add, rekey, rename, remove. A key is write-only here: a page sends one and never
              reads it back.
            </p>
            <p>
              A key goes in and is never read back — a generated one never enters this browser, and
              a pasted one is sent once and dropped. Rename and remove carry no key at all. Every
              action rewrites the config file; the run takes it at the next restart.
            </p>
          </>
        }
      >
        <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
          {pendingRestart ? <span className="badge amber">restart pending</span> : null}
          {file?.matches_running === true ? <span className="badge dim">file in sync</span> : null}
          <button type="button" className="btn ghost sm" onClick={() => void refresh()} title="Re-read the channels and the file">
            <RefreshCw size={13} /> Reload
          </button>
          <button
            type="button"
            className="btn"
            onClick={() => (panel?.kind === "add" ? closePanel() : openPanel({ kind: "add" }))}
            aria-expanded={panel?.kind === "add"}
          >
            <Plus size={14} /> {panel?.kind === "add" ? "Close" : "Add channel…"}
          </button>
        </div>
      </PageTitle>


      {pendingRestart ? (
        <div className="notice warn">
          <AlertTriangle size={16} />
          <span>
            <b>Restart pending</b> — the file on disk is not what this run armed. Nothing new is on air until the daemon restarts.
          </span>
        </div>
      ) : null}

      <div className="chips" aria-label="channels in this config">
        <span className="chip">file <b>{file?.source ?? "unknown"}</b></span>
        <span className="chip"><b>{rows.length}</b> channel(s)</span>
        <span className="chip"><b>{ofProtocol(rows, "meshtastic").length}</b> Meshtastic · <b>{ofProtocol(rows, "meshcore").length}</b> MeshCore</span>
        {file && file.redacted.length > 0 ? <span className="chip"><b>{file.redacted.length}</b> redacted field(s) in /api/config</span> : null}
      </div>

      {rows.length === 0 ? (
        <section className="card pad" aria-label="no channels">
          <div className="empty">
            <div className="big">◍</div>
            <p>This config has no <code>[channel]</code> and no <code>[[mc_channels]]</code> table.</p>
            <p className="n">
              Add one and the daemon writes the block — a generated key is never shown to you. Until then nothing is decrypted
              and sends are refused.
            </p>
            <button type="button" className="btn primary" style={{ marginTop: 12 }} onClick={() => openPanel({ kind: "add" })}>
              <Plus size={14} /> Add channel…
            </button>
          </div>
        </section>
      ) : (
        <section className="card pad table-wrap" aria-label="channels">
          <table className="data">
            <thead>
              <tr>
                <th>Channel</th>
                <th>Hash</th>
                <th>Key</th>
                <th>Egress</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row) => {
                const key = rowKey(row);
                const isPending = pending?.row === key;
                // Named on every row, not just the marked one: after a remove the
                // egress moves, and "which row does a send use" should be readable
                // without hunting for the one teal badge.
                const egress = ofProtocol(rows, row.protocol).find((r) => r.is_tx_default) ?? null;
                return (
                  <tr key={key} className={isPending ? "pending" : undefined}>
                    <td>
                      <span className="badge dim">{protocolLabel(row.protocol)}</span>
                      <div className="mono" style={{ marginTop: 6 }}>{row.name}</div>
                      <div className="hist-label" style={{ marginTop: 2 }}>
                        {tableName(row.protocol)} · index {row.index}
                      </div>
                    </td>
                    <td>
                      {row.hash ? (
                        <>
                          <span className="mono">0x{row.hash}</span>
                          {/* Gap 10: an AEAD row's hash is the CTR one XORed with
                              `0xAE`, and its body is AES-CCM. Marked here because
                              the header byte alone cannot say it, and a peer that
                              guesses wrong cannot open the channel at all. */}
                          {row.use_aead ? (
                            <div style={{ marginTop: 6 }}>
                              <span
                                className="badge dim"
                                title="use_aead: AES-CCM, and this hash is the CTR one XORed with 0xAE"
                              >
                                AEAD
                              </span>
                            </div>
                          ) : null}
                          <div className="hist-label" style={{ marginTop: 2 }}>frame header</div>
                        </>
                      ) : (
                        <>
                          <span className="badge red"><CircleSlash size={11} /> unreadable</span>
                          <div className="hist-label" style={{ marginTop: 2 }}>no hash without a key that decodes</div>
                        </>
                      )}
                    </td>
                    <td>
                      {/* `key` is required by the contract, and read defensively anyway: a
                          dashboard that throws on one missing field shows the operator
                          nothing at all, and this one is read-only about the key. */}
                      {row.key?.ok ? (
                        <>
                          <span className="mono">{row.key?.bytes ?? "?"} B</span>
                          <div className="hist-label" style={{ marginTop: 2 }}>decodes</div>
                          {/* Two kinds of "this key was not typed by you". A one-byte
                              Meshtastic PSK is firmware's published key #n — public bytes,
                              chosen by an index. A MeshCore `#hashtag` row holds no key at
                              all: its secret is derived from the name. Both are said here,
                              because a row that looks like a secret and is not one is worse
                              than a row that admits it. */}
                          {row.key?.psk_index != null ? (
                            <div style={{ marginTop: 6 }}>
                              <span className="badge dim" title="A one-byte psk_b64 is firmware’s published short PSK list: the byte is the index. The bytes are in every firmware binary.">
                                published key #{row.key.psk_index}
                              </span>
                            </div>
                          ) : null}
                          {row.key?.derived ? (
                            <div style={{ marginTop: 6 }}>
                              <span className="badge amber" title="sha256(“#name”) is the key, so anyone who can guess the name can read this channel. The file holds no secret.">
                                derived from name — not private
                              </span>
                            </div>
                          ) : null}
                          {row.key?.note ? (
                            <div className="hist-label" style={{ marginTop: 6 }}>{row.key.note}</div>
                          ) : null}
                        </>
                      ) : (
                        <span className="muted-note">{row.key?.error ?? "the key does not decode"}</span>
                      )}
                    </td>
                    <td>
                      {row.is_tx_default ? (
                        <span className="badge teal" title="A transmit signs with this row: Meshtastic’s [channel], or MeshCore’s mc_channels[0]">
                          <Send size={11} /> default egress
                        </span>
                      ) : (
                        <span className="hist-label">{egress ? `egress is ${egress.name}` : "no egress in this table"}</span>
                      )}
                    </td>
                    <td>
                      {busyRow === key ? (
                        <span className="muted-note">writing…</span>
                      ) : (
                        <div className="channel-actions">
                          {isPending ? (
                            <>
                              {/* The consequences and the second click live in one panel below
                                  the table — a table cell is too small to say what a remove does
                                  to the egress. The row says where to look, and can be stood
                                  down from here. */}
                              <span className="muted-note">
                                {pending?.action === "generate" ? "replacing the key — confirm below" : "removing — confirm below"}
                              </span>
                              <button type="button" className="btn sm ghost" onClick={() => setPending(null)}>Cancel</button>
                            </>
                          ) : (
                            <>
                              <button
                                type="button"
                                className="btn sm"
                                disabled={busy}
                                onClick={() => openPanel({ kind: "set", row: key })}
                                title={`Send a ${keyNoun(row.protocol)} for ${row.name} — once, never read back`}
                              >
                                <KeyRound size={13} /> Set key…
                              </button>
                              <button
                                type="button"
                                className="btn sm ghost"
                                disabled={busy}
                                onClick={() => {
                                  closePanel();
                                  setOutcome(null);
                                  setPending({ row: key, action: "generate" });
                                }}
                                title="Ask the daemon for a fresh key. It is written to the file and never shown."
                              >
                                <WandSparkles size={13} /> Generate key
                              </button>
                              <button
                                type="button"
                                className="btn sm ghost"
                                disabled={busy}
                                onClick={() => openPanel({ kind: "rename", row: key })}
                                title={`Rename ${row.name} — the key is not touched`}
                              >
                                <Pencil size={13} /> Rename…
                              </button>
                              <button
                                type="button"
                                className="btn sm ghost"
                                disabled={busy}
                                onClick={() => {
                                  closePanel();
                                  setOutcome(null);
                                  setPending({ row: key, action: "remove" });
                                }}
                                title={`Remove the ${tableName(row.protocol)} entry named ${row.name}`}
                              >
                                <Trash2 size={13} /> Remove
                              </button>
                            </>
                          )}
                        </div>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </section>
      )}

      <BuiltInChannels value={defaults} />

      {panel?.kind === "add" ? (
        <AddPanel
          rows={rows}
          busy={busy}
          error={panelError}
          onSubmit={submitAdd}
          onClose={closePanel}
          onUseExisting={(kind, target) => openPanel({ kind, row: target })}
          onRemoveExisting={(target) => {
            closePanel();
            setOutcome(null);
            setPending({ row: target, action: "remove" });
          }}
        />
      ) : null}

      {panel?.kind === "rename" && panelRow ? (
        <RenameDialog
          row={panelRow}
          rows={rows}
          busy={busy}
          error={panelError}
          onSubmit={(newName) => submitRename(panelRow, newName)}
          onClose={closePanel}
        />
      ) : null}

      {panel?.kind === "set" && panelRow ? (
        <KeyDialog
          protocol={panelRow.protocol}
          name={panelRow.name}
          error={panelError}
          busy={busy}
          aead={panelRow.use_aead}
          hasAead={panelRow.protocol === "meshtastic"}
          onSubmit={(value, useAead) => submitKey(panelRow, value, useAead)}
          onClose={closePanel}
        />
      ) : null}

      {pending && pendingRow ? (
        <ConfirmPanel
          row={pendingRow}
          rows={rows}
          action={pending.action}
          busy={busy}
          onConfirm={() => (pending.action === "generate" ? runGenerate(pendingRow) : runRemove(pendingRow))}
          onCancel={() => setPending(null)}
        />
      ) : null}

      {outcome ? (
        <section className={`notice ${outcome.kind === "ok" ? "ok" : "err"}`} aria-live="polite">
          {outcome.kind === "ok" ? <CheckCircle2 size={16} /> : <AlertCircle size={16} />}
          <span>
            <b>{outcome.title}</b>
            {outcome.lines.map((l, i) => <div key={i} style={{ marginTop: 6 }}>{l}</div>)}
            {outcome.warnings.map((w, i) => <div key={`w${i}`} style={{ marginTop: 6, fontSize: 12.5 }}>· {w}</div>)}
            {outcome.written || outcome.backup ? (
              <div className="chips" style={{ marginTop: 8 }}>
                {outcome.written ? <span className="chip">wrote <b>{outcome.written}</b></span> : null}
                {outcome.backup ? <span className="chip">backup <b>{outcome.backup}</b></span> : null}
              </div>
            ) : null}
          </span>
        </section>
      ) : null}

      <footer className="page-foot">
        <Info size={13} />
        <span>
          Every action here is <code>POST /api/config/channels</code> with an action of set, rename or
          remove. It writes the file, never the radio — restart to bind what it wrote.
        </span>
      </footer>
    </>
  );
}

/* ── published default keys ───────────────────────────────────────────────── */

/**
 * The two **published** default keys, as `effective.default_channel` reports
 * them: firmware's default PSK (Meshtastic) and the `Public` group secret
 * (MeshCore). They are shown *beside* the file's table, never inside it — these
 * rows are not editable and are switched by `[relay] default_channel`, not by a
 * channel write. They are not, however, both receive-only: MeshCore's hash comes
 * from the key alone, so `Public` is one addressable channel and holds the
 * MeshCore transmit default whenever the file names no `[[mc_channels]]` row.
 *
 * Nothing here is secret material: the bytes ship in every firmware binary, and
 * the hash is what every frame header already carries in the clear. The page
 * still never receives them — `bytes` is a length and `source` is a citation —
 * so the one rule this page lives by has no exception.
 */
function BuiltInChannels({ value }: { value: DefaultChannel | null }) {
  if (!value) return null;
  const halves = [value.meshtastic, value.meshcore].filter((h): h is BuiltinChannel => !!h);
  const armed = value.armed && halves.length > 0;

  return (
    <section className="card pad" aria-label="published default keys">
      <div className="section-title">
        <h2>Published default keys</h2>
        <span className="hist-label">
          {value.meshcore?.is_tx_default ? "RX · MeshCore TX default" : "RX only"}
        </span>
        <span className="rule" />
        <span className={armed ? "badge teal" : "badge dim"}>
          {armed ? <ShieldCheck size={11} /> : <CircleSlash size={11} />}
          {armed ? "armed" : "not armed"}
        </span>
      </div>
      <p className="n" style={{ marginTop: 10 }}>
        Firmware's own keys, not rows of your file. <code>[relay] default_channel</code> switches
        them. Meshtastic's default only ever receives; MeshCore's <b>Public</b> is one addressable
        channel and signs a MeshCore send whenever the file names no <code>[[mc_channels]]</code>{" "}
        row.
      </p>

      {!armed ? (
        <p className="n" style={{ marginTop: 10 }}>
          <code>[relay] default_channel = false</code> — this run decrypts only what the file arms.
          A frame on a public channel is counted and not read.
        </p>
      ) : (
        <>
          <div className="table-wrap" style={{ marginTop: 10 }}>
            <table className="data">
              <thead>
                <tr>
                  <th>Key</th>
                  <th>Hash</th>
                  <th>Length</th>
                  <th>What it can open</th>
                </tr>
              </thead>
              <tbody>
                {halves.map((row) => (
                  <tr key={row.name}>
                    <td>
                      <div className="mono">{row.name}</div>
                      <div className="hist-label" style={{ marginTop: 2 }}>
                        {row.builtin ? (
                          <>built in · {row.source}</>
                        ) : (
                          <>this is a row of the file’s own table</>
                        )}
                      </div>
                    </td>
                    <td>
                      <span className="mono">0x{row.hash}</span>
                      <div className="hist-label" style={{ marginTop: 2 }}>frame header</div>
                    </td>
                    <td>
                      <span className="mono">{row.bytes} B</span>
                      {row.psk_index != null ? (
                        <div className="hist-label" style={{ marginTop: 2 }}>short PSK #{row.psk_index}</div>
                      ) : null}
                    </td>
                    <td>
                      {/* A sentence, not a label: `.hist-label` uppercases and
                          letter-spaces, which turns prose into a shouted
                          caption. The one-word caveat keeps that face. */}
                      <span>{row.note}</span>
                      <div style={{ marginTop: 6 }}>
                        {/* Per row, not per card. MeshCore's `Public` signs a send
                            while the file names no `[[mc_channels]]` row, and a
                            card-wide "receive only" over that row is the same lie
                            the operator met as "channel not defined". */}
                        <span
                          className={row.is_tx_default ? "badge teal" : "badge dim"}
                          title={
                            row.is_tx_default
                              ? "engine::mc_egress signs a MeshCore send with these bytes while " +
                                "the file names no [[mc_channels]] row"
                              : "the file's own rows sign every send this run makes"
                          }
                        >
                          {row.is_tx_default ? "signs a MeshCore send" : "receive only"}
                        </span>
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          <details className="inline-help">
            <summary>How the two default keys differ</summary>
            <p className="n">
              A <b>Meshtastic</b> hash is derived from key <b>and</b> channel name, so the key is
              tried against any hash nothing else covers. A <b>MeshCore</b> hash is{" "}
              <code>sha256(secret)[0]</code>, so it answers exactly one hash (
              {value.meshcore ? <code>0x{value.meshcore.hash}</code> : "not armed"}). A frame
              neither opens belongs to a key this daemon does not hold, and the snoop feed says so.
            </p>
          </details>
        </>
      )}
    </section>
  );
}

/* ── add ──────────────────────────────────────────────────────────────────── */

/**
 * The Add panel. `set` is an upsert, so adding is a `set` addressed at a name the
 * file does not have — there is no separate add verb, and the panel says so by
 * refusing a name that already exists rather than silently rekeying it.
 *
 * Meshtastic is a single `[channel]` table, so a second Meshtastic row is not a
 * thing this file can hold: the panel names the row it would collide with and
 * offers that row's own actions instead of a submit that would only 409.
 *
 * The pasted key (paste mode only) is this component's own state, cleared on
 * submit and destroyed on unmount.
 */
function AddPanel({
  rows, busy, error, onSubmit, onClose, onUseExisting, onRemoveExisting,
}: {
  rows: ChannelRow[];
  busy: boolean;
  error: string | null;
  onSubmit: (body: ChannelWrite) => void;
  onClose: () => void;
  onUseExisting: (kind: "set" | "rename", rowKey: string) => void;
  /** Arms that row's remove confirm — the panel does not delete, it hands the
   * operator to the one place that asks twice. */
  onRemoveExisting: (rowKey: string) => void;
}) {
  const mtRow = rows.find((r) => r.protocol === "meshtastic") ?? null;
  const [protocol, setProtocol] = useState<ChannelProtocol>(mtRow ? "meshcore" : "meshtastic");
  const [name, setName] = useState("");
  const [mode, setMode] = useState<"generate" | "paste">("generate");
  const [value, setValue] = useState("");

  const trimmed = name.trim();
  const problem = nameProblem(trimmed);
  const dupe = trimmed ? rows.find((r) => r.protocol === protocol && r.name === trimmed) ?? null : null;
  const singleTable = protocol === "meshtastic" && mtRow !== null;
  const keyMissing = mode === "paste" && !value.trim();
  const blocked = !!problem || !!dupe || singleTable || keyMissing || busy;

  return (
    <section className="card pad" aria-label="Add a channel">
      <div className="section-title" style={{ marginTop: 0 }}>
        <h2>Add channel</h2>
        <span className="rule" />
      </div>

      <p className="n">
        The daemon writes the block into the file and answers <code>restart_required</code>. Generate is the default because a
        generated key never appears here — nothing to copy, nothing to lose.
      </p>

      <form
        className="key-form"
        onSubmit={(e) => {
          e.preventDefault();
          if (blocked) return;
          const key = value.trim();
          setValue("");
          onSubmit(
            mode === "paste" && key
              ? { protocol, name: trimmed, action: "set", secret_b64: key }
              : { protocol, name: trimmed, action: "set", generate: true },
          );
        }}
      >
        <div className="fgrid fgrid-2">
          <label className="field">
            Protocol
            <select className="input" value={protocol} onChange={(e) => setProtocol(e.target.value as ChannelProtocol)}>
              <option value="meshtastic">
                {mtRow ? `Meshtastic — ${mtRow.name} already holds [channel]` : "Meshtastic — [channel]"}
              </option>
              <option value="meshcore">MeshCore — [[mc_channels]]</option>
            </select>
          </label>
          <label className="field">
            Name
            <input
              className="input mono"
              type="text"
              autoComplete="off"
              spellCheck={false}
              maxLength={NAME_MAX}
              placeholder={protocol === "meshcore" ? "dmb" : "longfast"}
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </label>
        </div>

        <div className="fgrid fgrid-2">
          <label className="field">
            Key
            <select className="input" value={mode} onChange={(e) => setMode(e.target.value === "paste" ? "paste" : "generate")}>
              <option value="generate">Generate on the daemon (32 B, never shown)</option>
              <option value="paste">Paste a key someone gave me</option>
            </select>
          </label>
          {mode === "generate" ? (
            <label className="field">
              Note
              <span className="muted-note">
                The daemon mints 32 bytes from the OS CSPRNG, writes them, and answers only the length and the hash.
              </span>
            </label>
          ) : (
            <label className="field">
              {keyNoun(protocol)} — base64
              <input
                className="input mono"
                type="password"
                autoComplete="off"
                spellCheck={false}
                placeholder="standard base64, decoding to 16 or 32 bytes"
                value={value}
                onChange={(e) => setValue(e.target.value)}
              />
            </label>
          )}
        </div>

        {mode === "paste" ? (
          <p className="muted-note">
            Sent once, never read back: no endpoint serves a key, and this page does not keep it in this browser.
          </p>
        ) : null}

        {singleTable && mtRow ? (
          <>
            <div className="notice warn">
              <AlertTriangle size={16} />
              <span>
                <b>Meshtastic has one <span className="mono">[channel]</span>.</b> This file already names{" "}
                <span className="mono">{mtRow.name}</span>
                {mtRow.hash ? ` (hash 0x${mtRow.hash})` : ""} — a second one is not a thing the format holds, and a
                different name here would be a rename in disguise. That row's own actions are below; removing it is how
                you start over.
              </span>
            </div>
            <div className="key-form-row">
              <button type="button" className="btn sm" onClick={() => onUseExisting("set", rowKey(mtRow))}>
                <KeyRound size={13} /> Set key on {mtRow.name}…
              </button>
              <button type="button" className="btn sm ghost" onClick={() => onUseExisting("rename", rowKey(mtRow))}>
                <Pencil size={13} /> Rename {mtRow.name}…
              </button>
              <button type="button" className="btn sm ghost" onClick={() => onRemoveExisting(rowKey(mtRow))}>
                <Trash2 size={13} /> Remove {mtRow.name}…
              </button>
            </div>
          </>
        ) : null}

        {dupe ? (
          <div className="notice warn">
            <AlertTriangle size={16} />
            <span>
              A {protocolLabel(protocol)} channel named <span className="mono">{dupe.name}</span> is already in the file. Add
              does not overwrite a key that is already in use — <b>Set key…</b> on that row is the honest action.
            </span>
          </div>
        ) : null}

        {trimmed && problem ? <p className="muted-note">Name: {problem}.</p> : null}

        {error ? (
          <div className="notice err">
            <AlertCircle size={16} />
            <span>
              <b>Refused.</b>
              {error.split("\n").map((line, i) => <div key={i} style={{ marginTop: 6 }}>{line}</div>)}
            </span>
          </div>
        ) : null}

        <div className="key-form-row">
          <button type="submit" className="btn primary" disabled={blocked}>
            <Plus size={14} /> {busy ? "Writing…" : "Add channel"}
          </button>
          <button type="button" className="btn ghost" onClick={onClose} disabled={busy}>
            Cancel
          </button>
          <span className="hist-label">
            {singleTable ? "pick MeshCore, or edit the existing Meshtastic row" : "the file is written; restart binds it"}
          </span>
        </div>
      </form>
    </section>
  );
}

/* ── rename ───────────────────────────────────────────────────────────────── */

/**
 * Rename: a name-only dialog, prefilled with the current name. The name is not a
 * secret, so prefilling it is fine — and it is still component state, never
 * persisted.
 *
 * The two airframes need different warnings and must not share one: Meshtastic's
 * channel hash is name ⊕ key, so renaming moves the air. MeshCore's derives from
 * the secret alone, so a rename there is a label in this file and nothing the net
 * can see.
 */
function RenameDialog({
  row, rows, busy, error, onSubmit, onClose,
}: {
  row: ChannelRow;
  rows: ChannelRow[];
  busy: boolean;
  error: string | null;
  onSubmit: (newName: string) => void;
  onClose: () => void;
}) {
  const [name, setName] = useState(row.name);
  const trimmed = name.trim();
  const problem = nameProblem(trimmed);
  const same = trimmed === row.name;
  const dupe = trimmed && !same ? rows.find((r) => r.protocol === row.protocol && r.name === trimmed) ?? null : null;
  const blocked = !!problem || same || !!dupe || busy;
  const isMt = row.protocol === "meshtastic";

  return (
    <section className="card pad" aria-label={`Rename ${row.name}`}>
      <div className="section-title" style={{ marginTop: 0 }}>
        <h2>Rename — {protocolLabel(row.protocol)} · {row.name}</h2>
        <span className="rule" />
      </div>

      <p className="n">
        The key is not touched and no key is asked for. What this changes depends on the airframe, and the two cases are not
        the same:
      </p>

      {isMt ? (
        <div className="notice warn">
          <AlertTriangle size={16} />
          <span>
            <b>Meshtastic: the channel hash is name ⊕ key, so this moves it</b> — from{" "}
            <span className="mono">{row.hash ? `0x${row.hash}` : "unreadable (no decoding key)"}</span> to a new value the
            daemon computes from the new name and the existing key. It cannot be shown here (that would need the key), so the
            write answers it and the notice repeats it as <span className="mono">old → new</span>. Peers on the old hash stop
            being decrypted here and this node stops being heard on it — both sides have to rename.
          </span>
        </div>
      ) : (
        <div className="notice">
          <Info size={16} />
          <span>
            <b>MeshCore: the hash derives from the secret alone, so it does not move.</b> The name is a label in this file —
            the air carries the hash, not the name — so renaming changes what you see, not what the net sees.
          </span>
        </div>
      )}

      <form
        className="key-form"
        onSubmit={(e) => {
          e.preventDefault();
          if (blocked) return;
          onSubmit(trimmed);
        }}
      >
        <label className="field">
          New name
          <input
            className="input mono"
            type="text"
            autoComplete="off"
            spellCheck={false}
            maxLength={NAME_MAX}
            autoFocus
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </label>

        {trimmed && problem ? <p className="muted-note">Name: {problem}.</p> : null}
        {same && trimmed ? <p className="muted-note">That is already the name — nothing to write.</p> : null}
        {dupe ? (
          <p className="muted-note">
            <span className="mono">{dupe.name}</span> is already a {protocolLabel(row.protocol)} channel here (index{" "}
            {dupe.index}); the name has to be free.
          </p>
        ) : null}

        {error ? (
          <div className="notice err">
            <AlertCircle size={16} />
            <span>
              <b>Refused.</b>
              {error.split("\n").map((line, i) => <div key={i} style={{ marginTop: 6 }}>{line}</div>)}
            </span>
          </div>
        ) : null}

        <div className="key-form-row">
          <button type="submit" className="btn primary" disabled={blocked}>
            <Pencil size={14} /> {busy ? "Writing…" : "Rename"}
          </button>
          <button type="button" className="btn ghost" onClick={onClose} disabled={busy}>
            Cancel
          </button>
          <span className="hist-label">key untouched · restart to bind the new name</span>
        </div>
      </form>
    </section>
  );
}

/* ── the two-step confirm for the destructive actions ─────────────────────── */

/**
 * Generate and Remove are destructive in different ways, and both say so before
 * the second click, using the rows on screen: which key stops working, where the
 * default egress goes, and what happens to sends when the last row of a protocol
 * goes away. The danger treatment appears only here — the first click is always
 * an ordinary button.
 */
function ConfirmPanel({
  row, rows, action, busy, onConfirm, onCancel,
}: {
  row: ChannelRow;
  rows: ChannelRow[];
  action: "generate" | "remove";
  busy: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  const siblings = ofProtocol(rows, row.protocol);
  const others = siblings.filter((r) => rowKey(r) !== rowKey(row));
  const next = others[0] ?? null;

  const lines: string[] = [];
  if (action === "generate") {
    lines.push("The daemon mints a fresh key (32 bytes by default), writes it, and never shows it to you.");
    lines.push(
      row.hash
        ? `Peers on the old key stop decoding until they adopt this one — the channel hash moves with it${
            row.protocol === "meshcore" ? " (MeshCore's hash derives from the secret)" : ""
          }.`
        : "This row has no key that decodes, so nothing is decoding it today.",
    );
  } else {
    lines.push(`The ${tableName(row.protocol)} entry named ${row.name} is deleted from the file, key and all.`);
    if (row.is_tx_default && next) {
      lines.push(`This is the default egress — it moves to ${next.name}${next.hash ? ` (hash 0x${next.hash})` : ""}.`);
    }
    if (others.length === 0) {
      lines.push(
        `It is the last ${protocolLabel(row.protocol)} channel: ${protocolLabel(row.protocol)} sends are refused until a ${tableName(row.protocol)} entry exists again.`,
      );
    }
  }
  lines.push("Nothing is on air until restart.");

  return (
    <section className="card pad confirm-panel" aria-label={`${action === "generate" ? "Generate a key for" : "Remove"} ${row.name}`}>
      <div className="section-title" style={{ marginTop: 0 }}>
        <h2>{action === "generate" ? `Replace the key on ${row.name}?` : `Remove ${row.name}?`}</h2>
        <span className="rule" />
      </div>

      <div className="chips" aria-label="the row this affects">
        <span className="chip">protocol <b>{protocolLabel(row.protocol)}</b></span>
        <span className="chip">name <b>{row.name}</b></span>
        <span className="chip">hash <b>{row.hash ? `0x${row.hash}` : "unreadable"}</b></span>
        <span className="chip">key <b>{row.key?.ok ? `${row.key?.bytes ?? "?"} B` : "unreadable"}</b></span>
        <span className="chip">{tableName(row.protocol)} · index <b>{row.index}</b></span>
        {row.is_tx_default ? <span className="chip"><b>default egress</b></span> : null}
      </div>

      <ul className="n confirm-list">
        {lines.map((l, i) => <li key={i}>{l}</li>)}
      </ul>

      <div className="key-form-row">
        <button type="button" className="btn danger" onClick={onConfirm} disabled={busy}>
          {action === "generate" ? <WandSparkles size={14} /> : <Trash2 size={14} />}
          {busy ? "Writing…" : action === "generate" ? `Replace the key on ${row.name}` : `Remove ${row.name}`}
        </button>
        <button type="button" className="btn ghost" onClick={onCancel} disabled={busy}>
          Cancel
        </button>
      </div>
    </section>
  );
}

/* ── the write-only key panel ─────────────────────────────────────────────── */

/**
 * The Set-key panel. It is the only place the value exists: a `password` input
 * whose state is local to this component, cleared before the request is sent and
 * destroyed when the panel unmounts. Nothing here reads or writes
 * `localStorage`, nothing puts the value in a `title`, a `placeholder`, a URL or
 * the console, and the field is never re-filled — not after a refusal, because a
 * page that cannot read a key back must not have kept one either.
 */
function KeyDialog({
  protocol, name, error, busy, aead, hasAead, onSubmit, onClose,
}: {
  protocol: ChannelProtocol;
  name: string;
  error: string | null;
  busy: boolean;
  /** Gap 10: what the row's file entry currently says, so the box opens on the
   * truth rather than a guess. A Meshtastic row always carries a `bool` (the
   * file's `#[serde(default)]`), so this is `undefined` only for MeshCore. */
  aead?: boolean;
  /** False for MeshCore, which has no AEAD channel: the box would be a lie. */
  hasAead: boolean;
  onSubmit: (value: string, useAead: boolean | undefined) => void;
  onClose: () => void;
}) {
  const [value, setValue] = useState("");
  const [useAead, setUseAead] = useState<boolean>(!!aead);
  const trimmed = value.trim();

  return (
    <section className="card pad" aria-label={`Set the key on ${name}`}>
      <div className="section-title" style={{ marginTop: 0 }}>
        <h2>Set the key — {protocolLabel(protocol)} · {name}</h2>
        <span className="rule" />
      </div>

      <p className="n">
        Paste the {keyNoun(protocol).toLowerCase()} once. It travels in this one request and is never read back — no endpoint
        serves a key, and this page does not keep it in this browser. Sending it, or closing this panel, clears the field.
      </p>

      <form
        className="key-form"
        onSubmit={(e) => {
          e.preventDefault();
          const v = trimmed;
          if (!v || busy) return;
          setValue("");
          // Send the flag only when the operator moved it: a plain rekey of a
          // file that states nothing must not invent `use_aead = false` into
          // text nobody has read (the backend leaves an absent flag alone).
          onSubmit(v, hasAead && useAead !== !!aead ? useAead : undefined);
        }}
      >
        <label className="field">
          {keyNoun(protocol)} — base64
          <input
            className="input mono"
            type="password"
            autoComplete="off"
            spellCheck={false}
            autoFocus
            placeholder="standard base64, decoding to 16 or 32 bytes"
            value={value}
            onChange={(e) => setValue(e.target.value)}
          />
        </label>

        <p className="muted-note">
          16 bytes is AES-128, 32 is AES-256. This replaces the key the file holds: the channel hash changes with it, peers on
          the old key stop decoding, and nothing is on air until restart.
        </p>

        {hasAead ? (
          <label className="field field-check">
            <input type="checkbox" checked={useAead} onChange={(e) => setUseAead(e.target.checked)} />
            <span>
              AEAD channel (AES-CCM)
              <span className="field-note">
                Set only if the peer's client shows <code>use_aead</code>. It changes two things at once — the
                channel answers a hash XORed with <code>0xAE</code>, and the body is AES-CCM instead of CTR — so a
                peer on the other setting cannot read this channel either way.
              </span>
            </span>
          </label>
        ) : null}

        {error ? (
          <div className="notice err">
            <AlertCircle size={16} />
            <span>
              <b>Refused.</b>
              {error.split("\n").map((line, i) => <div key={i} style={{ marginTop: 6 }}>{line}</div>)}
            </span>
          </div>
        ) : null}

        <div className="key-form-row">
          <button type="submit" className="btn primary" disabled={!trimmed || busy}>
            <KeyRound size={14} /> {busy ? "Writing…" : "Write key"}
          </button>
          <button type="button" className="btn ghost" onClick={onClose} disabled={busy}>
            Cancel
          </button>
          <span className="hist-label">the field is cleared the moment you send it</span>
        </div>
      </form>
    </section>
  );
}
