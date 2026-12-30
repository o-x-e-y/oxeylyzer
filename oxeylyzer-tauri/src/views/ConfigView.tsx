import { createEffect, createSignal, For, Index, on, Show } from "solid-js";
import Dropdown from "../components/Dropdown";
import {
  getConfig,
  setConfig,
  getDefaults,
  listWeightPresets,
  saveWeightPreset,
  loadWeightPreset,
  type ConfigDto,
  type WeightsDto,
} from "../api";
import { dataVersion, refreshStore } from "../store";

function NumInput(props: {
  label: string;
  value: number;
  onChange: (_v: number) => void;
  step?: number;
  tooltip?: string;
}) {
  let input!: HTMLInputElement;
  // Only write the field when the value changes from outside (reset, preset,
  // reload). Writing it back on every keystroke eats a typed "-" or "0.".
  createEffect(() => {
    const v = props.value;
    if (parseFloat(input.value) !== v) input.value = String(v);
  });
  return (
    <div class="flex items-center gap-2">
      <label class="text-xs text-neutral-400 font-mono w-44 shrink-0" title={props.tooltip}>
        {props.label}
      </label>
      <input
        ref={(el) => (input = el)}
        type="number"
        class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-sm px-2 py-0.5 w-28 text-right"
        step={props.step ?? 0.1}
        onInput={(e) => {
          const v = parseFloat(e.currentTarget.value);
          if (!isNaN(v)) props.onChange(v);
        }}
      />
    </div>
  );
}

export default function ConfigView() {
  const [config, setConfigState] = createSignal<ConfigDto | null>(null);
  // The config as last loaded or saved; the form is dirty when it differs.
  const [loaded, setLoaded] = createSignal<ConfigDto | null>(null);
  const [stale, setStale] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [msg, setMsg] = createSignal<{ text: string; ok: boolean } | null>(null);
  const [presetName, setPresetName] = createSignal("");
  const [presets, setPresets] = createSignal<string[]>([]);
  const [presetChoice, setPresetChoice] = createSignal("");

  const dirty = () => JSON.stringify(config()) !== JSON.stringify(loaded());

  async function load() {
    try {
      const [cfg, ps] = await Promise.all([getConfig(), listWeightPresets()]);
      setConfigState(cfg);
      setLoaded(cfg);
      setPresets(ps);
      setStale(false);
    } catch (e) {
      setMsg({ text: String(e), ok: false });
    }
  }

  // The config also changes through language switches and edits to config.toml.
  // Reload with it unless that would throw away unsaved edits — then say so.
  createEffect(
    on(dataVersion, async () => {
      if (!dirty()) return load();
      const current = await getConfig();
      if (JSON.stringify(current) !== JSON.stringify(loaded())) setStale(true);
    }),
  );

  function updateWeight(key: keyof WeightsDto, value: number) {
    const c = config();
    if (!c) return;
    setConfigState({ ...c, weights: { ...c.weights, [key]: value } });
  }

  function updateFingerWeight(key: string, value: number) {
    const c = config();
    if (!c) return;
    setConfigState({
      ...c,
      weights: {
        ...c.weights,
        finger_weights: { ...c.weights.finger_weights, [key]: value },
      },
    });
  }

  function updateWeightPerFinger(name: "off_home" | "bottom_row", key: string, value: number) {
    const c = config();
    if (!c) return;
    setConfigState({
      ...c,
      weights: {
        ...c.weights,
        [name]: { ...c.weights[name], [key]: value },
      },
    });
  }

  async function handleSave() {
    const c = config();
    if (!c) return;
    setSaving(true);
    setMsg(null);
    try {
      await setConfig(c);
      setLoaded(c);
      setStale(false);
      await refreshStore();
      setMsg({ text: "Config saved and engine reloaded.", ok: true });
    } catch (e) {
      setMsg({ text: String(e), ok: false });
    } finally {
      setSaving(false);
    }
  }

  async function handleResetDefaults() {
    try {
      const defaults = await getDefaults();
      setConfigState((c) => (c ? { ...c, weights: defaults.weights } : null));
    } catch (e) {
      setMsg({ text: String(e), ok: false });
    }
  }

  async function savePreset() {
    const name = presetName().trim();
    const c = config();
    if (!name || !c) return;
    try {
      await saveWeightPreset(name, c.weights);
      const ps = await listWeightPresets();
      setPresets(ps);
      setPresetName("");
      setMsg({ text: `Preset "${name}" saved.`, ok: true });
    } catch (e) {
      setMsg({ text: String(e), ok: false });
    }
  }

  async function handleLoadPreset() {
    const c = config();
    const name = presetChoice();
    if (!c || !name) return;
    try {
      const weights = await loadWeightPreset(name);
      setConfigState({ ...c, weights });
      setMsg({ text: `Loaded preset "${name}" — Save & Apply to use it.`, ok: true });
    } catch (e) {
      setMsg({ text: String(e), ok: false });
    }
  }

  function exportWeights() {
    const c = config();
    if (!c) return;
    const { finger_weights, off_home, bottom_row, ...flat } = c.weights;
    const section = (name: string, values: Record<string, number>) =>
      [`[${name}]`, ...Object.entries(values).map(([k, v]) => `${k} = ${v}`)].join("\n");
    const text = [
      section("weights", flat),
      section("weights.finger_weights", finger_weights),
      section("weights.off_home", off_home),
      section("weights.bottom_row", bottom_row),
    ].join("\n\n");
    navigator.clipboard
      .writeText(text)
      .then(() => setMsg({ text: "Weights copied to clipboard.", ok: true }))
      .catch((e) => setMsg({ text: `Copying failed: ${e}`, ok: false }));
  }

  return (
    <div class="flex-1 min-h-0 overflow-y-auto flex flex-col gap-4 max-w-2xl">
      <h1 class="text-lg font-mono text-neutral-300">Config</h1>

      <Show when={config()}>
        {(cfg) => (
          <div class="flex flex-col gap-4">
            <Show when={stale()}>
              <div class="flex items-center gap-3 border border-yellow-800 px-2 py-1 text-xs font-mono text-yellow-400">
                <span class="flex-1">
                  The config changed since you started editing (language switch or config.toml
                  edit). Saving overwrites those changes.
                </span>
                <button
                  class="border border-yellow-800 px-2 py-0.5 hover:bg-yellow-900/30"
                  onClick={load}
                >
                  discard my edits
                </button>
              </div>
            </Show>
            {/* Paths & limits */}
            <section class="border border-neutral-700 p-4 flex flex-col gap-3">
              <div class="text-xs text-neutral-500 uppercase tracking-widest">Paths & Limits</div>
              <div class="flex flex-col gap-1">
                <label class="text-xs text-neutral-500 font-mono">Corpus path</label>
                <input
                  class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-xs px-2 py-1"
                  value={cfg().corpus}
                  onInput={(e) => setConfigState({ ...cfg(), corpus: e.currentTarget.value })}
                />
              </div>
              <div class="flex flex-col gap-1">
                <label class="text-xs text-neutral-500 font-mono">Layout paths</label>
                <Index each={cfg().layouts}>
                  {(path, i) => (
                    <div class="flex gap-1">
                      <input
                        class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-xs px-2 py-1 flex-1"
                        value={path()}
                        onInput={(e) => {
                          const next = [...cfg().layouts];
                          next[i] = e.currentTarget.value;
                          setConfigState({ ...cfg(), layouts: next });
                        }}
                      />
                      <button
                        class="border border-neutral-700 font-mono text-xs px-2 py-1 hover:bg-neutral-700 text-neutral-400"
                        onClick={() =>
                          setConfigState({
                            ...cfg(),
                            layouts: cfg().layouts.filter((_, j) => j !== i),
                          })
                        }
                      >
                        ✕
                      </button>
                    </div>
                  )}
                </Index>
                <button
                  class="self-start border border-neutral-700 font-mono text-xs px-2 py-1 hover:bg-neutral-700 text-neutral-400 mt-0.5"
                  onClick={() => setConfigState({ ...cfg(), layouts: [...cfg().layouts, ""] })}
                >
                  + add path
                </button>
              </div>
              <div class="grid grid-cols-2 gap-3">
                <NumInput
                  label="Trigram precision"
                  value={cfg().trigram_precision}
                  step={1000}
                  tooltip="Number of trigrams used for scoring. Higher = more accurate but slower."
                  onChange={(v) =>
                    setConfigState({
                      ...cfg(),
                      trigram_precision: Math.floor(v),
                    })
                  }
                />
                <NumInput
                  label="Max cores"
                  value={cfg().max_cores}
                  step={1}
                  tooltip="Maximum CPU threads used for generation."
                  onChange={(v) => setConfigState({ ...cfg(), max_cores: Math.floor(v) })}
                />
              </div>
            </section>

            {/* Bigram penalties */}
            <section class="border border-neutral-700 p-4 flex flex-col gap-2">
              <div class="text-xs text-neutral-500 uppercase tracking-widest mb-1">
                Bigram Weights
              </div>
              <NumInput
                label="sfbs"
                value={cfg().weights.sfbs}
                tooltip="Same-finger bigram penalty (negative = penalty)"
                onChange={(v) => updateWeight("sfbs", v)}
              />
              <NumInput
                label="skbs"
                value={cfg().weights.skbs}
                tooltip="Same-key bigram penalty, as if the finger moves by one key"
                onChange={(v) => updateWeight("skbs", v)}
              />
              <NumInput
                label="sfs (skip)"
                value={cfg().weights.sfs}
                tooltip="Same-finger skip penalty"
                onChange={(v) => updateWeight("sfs", v)}
              />
              <NumInput
                label="lateral_penalty"
                value={cfg().weights.lateral_penalty}
                tooltip="Multiplier applied to lateral stretch distances"
                onChange={(v) => updateWeight("lateral_penalty", v)}
              />
              <NumInput
                label="stretches"
                value={cfg().weights.stretches}
                tooltip="Stretch bigram penalty"
                onChange={(v) => updateWeight("stretches", v)}
              />
              <NumInput
                label="pinky_ring_bigrams"
                value={cfg().weights.pinky_ring_bigrams}
                tooltip="Pinky-ring bigram penalty"
                onChange={(v) => updateWeight("pinky_ring_bigrams", v)}
              />
            </section>

            {/* Trigram rewards/penalties */}
            <section class="border border-neutral-700 p-4 flex flex-col gap-2">
              <div class="text-xs text-neutral-500 uppercase tracking-widest mb-1">
                Trigram Weights
              </div>
              <NumInput
                label="inrolls"
                value={cfg().weights.inrolls}
                onChange={(v) => updateWeight("inrolls", v)}
              />
              <NumInput
                label="outrolls"
                value={cfg().weights.outrolls}
                onChange={(v) => updateWeight("outrolls", v)}
              />
              <NumInput
                label="onehands"
                value={cfg().weights.onehands}
                onChange={(v) => updateWeight("onehands", v)}
              />
              <NumInput
                label="alternates"
                value={cfg().weights.alternates}
                onChange={(v) => updateWeight("alternates", v)}
              />
              <NumInput
                label="alternates_sfs"
                value={cfg().weights.alternates_sfs}
                onChange={(v) => updateWeight("alternates_sfs", v)}
              />
              <NumInput
                label="redirects"
                value={cfg().weights.redirects}
                onChange={(v) => updateWeight("redirects", v)}
              />
              <NumInput
                label="redirects_sfs"
                value={cfg().weights.redirects_sfs}
                onChange={(v) => updateWeight("redirects_sfs", v)}
              />
              <NumInput
                label="bad_redirects"
                value={cfg().weights.bad_redirects}
                onChange={(v) => updateWeight("bad_redirects", v)}
              />
              <NumInput
                label="bad_redirects_sfs"
                value={cfg().weights.bad_redirects_sfs}
                onChange={(v) => updateWeight("bad_redirects_sfs", v)}
              />
            </section>

            {/* Finger weights */}
            <section class="border border-neutral-700 p-4 flex flex-col gap-2">
              <div class="text-xs text-neutral-500 uppercase tracking-widest mb-1">
                Finger Weights
              </div>
              <div class="grid grid-cols-2 gap-x-6 gap-y-1">
                {(
                  [
                    ["lp", "Left pinky"],
                    ["lr", "Left ring"],
                    ["lm", "Left middle"],
                    ["li", "Left index"],
                    ["lt", "Left thumb"],
                    ["rt", "Right thumb"],
                    ["ri", "Right index"],
                    ["rm", "Right middle"],
                    ["rr", "Right ring"],
                    ["rp", "Right pinky"],
                  ] as [string, string][]
                ).map(([key, label]) => (
                  <NumInput
                    label={label}
                    value={(cfg().weights.finger_weights as any)[key]}
                    step={0.1}
                    onChange={(v) => updateFingerWeight(key, v)}
                  />
                ))}
              </div>
            </section>

            {/* Finger usage */}
            {(
              [
                ["off_home", "Off Home"],
                ["bottom_row", "Bottom Row"],
              ] as ["off_home" | "bottom_row", string][]
            ).map(([name, title]) => (
              <section class="border border-neutral-700 p-4 flex flex-col gap-2">
                <div class="text-xs text-neutral-500 uppercase tracking-widest mb-1">{title}</div>
                <div class="grid grid-cols-2 gap-x-6 gap-y-1">
                  {(
                    [
                      ["pinky", "Pinky"],
                      ["ring", "Ring"],
                      ["middle", "Middle"],
                      ["index", "Index"],
                      ["thumb", "Thumb"],
                    ] as [string, string][]
                  ).map(([key, label]) => (
                    <NumInput
                      label={label}
                      value={(cfg().weights[name] as any)[key]}
                      step={0.1}
                      onChange={(v) => updateWeightPerFinger(name, key, v)}
                    />
                  ))}
                </div>
              </section>
            ))}

            {/* Presets */}
            <section class="border border-neutral-700 p-4 flex flex-col gap-3">
              <div class="text-xs text-neutral-500 uppercase tracking-widest">Weight Presets</div>
              <Show when={presets().length > 0}>
                <div class="flex gap-2 items-center">
                  <Dropdown class="flex-1" value={presetChoice()} onChange={setPresetChoice}>
                    <option value="">— select preset —</option>
                    <For each={presets()}>{(name) => <option value={name}>{name}</option>}</For>
                  </Dropdown>
                  <button
                    class="border border-neutral-600 font-mono text-sm px-3 py-1 hover:bg-neutral-700 disabled:opacity-40"
                    disabled={!presetChoice()}
                    onClick={handleLoadPreset}
                  >
                    Load
                  </button>
                </div>
              </Show>
              <div class="flex gap-2">
                <input
                  class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-sm px-2 py-1 w-44"
                  placeholder="preset name…"
                  value={presetName()}
                  onInput={(e) => setPresetName(e.currentTarget.value)}
                  onKeyDown={(e) => e.key === "Enter" && savePreset()}
                />
                <button
                  class="border border-neutral-600 font-mono text-sm px-3 py-1 hover:bg-neutral-700"
                  onClick={savePreset}
                >
                  Save preset
                </button>
              </div>
            </section>

            {/* Actions */}
            <div class="flex gap-3 flex-wrap">
              <button
                class="border border-neutral-500 font-mono text-sm px-4 py-1.5 hover:bg-neutral-700 disabled:opacity-40"
                disabled={saving()}
                onClick={handleSave}
              >
                {saving() ? "Saving…" : "Save & Apply"}
              </button>
              <button
                class="border border-neutral-600 font-mono text-sm px-4 py-1.5 hover:bg-neutral-700"
                onClick={handleResetDefaults}
              >
                Reset to defaults
              </button>
              <button
                class="border border-neutral-600 font-mono text-sm px-4 py-1.5 hover:bg-neutral-700"
                onClick={exportWeights}
              >
                Copy weights to clipboard
              </button>
            </div>

            <Show when={msg()}>
              {(m) => (
                <div
                  class="text-xs font-mono border px-2 py-1"
                  classList={{
                    "border-neutral-700 text-neutral-400": m().ok,
                    "border-red-800 text-red-400": !m().ok,
                  }}
                >
                  {m().text}
                </div>
              )}
            </Show>
          </div>
        )}
      </Show>
    </div>
  );
}
