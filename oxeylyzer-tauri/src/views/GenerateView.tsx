import { createEffect, createMemo, createSignal, For, on, onCleanup, onMount, Show } from "solid-js";
import KeyboardDisplay from "../components/KeyboardDisplay";
import LayoutSearch from "../components/LayoutSearch";
import RuleList from "../components/RuleList";
import Dropdown from "../components/Dropdown";
import FingerStats from "../components/FingerStats";
import { AnalyzeStatColumns } from "../components/StatColumns";
import { appStore, dataVersion } from "../store";
import { analyzeGenerated, startGenerate, saveGeneratedLayout, cancelGenerate } from "../api";
import type { Layout } from "../types";
import { listen } from "@tauri-apps/api/event";

type SaveState = { name: string; savedAs: string | null };

// The same defaults as in the REPL. Searching for rules or swaps takes a lot longer for each layout.
const DEFAULT_COUNT = 700;
const DEFAULT_COUNT_WITH_SEARCH = 250;
const DEFAULT_MAX_RULES = 10;
const DEFAULT_MAX_SWAPS = 8;

const ALGORITHMS: { id: string; label: string; hint: string }[] = [
  { id: "hill", label: "hill climb", hint: "fastest — many layouts per second" },
  { id: "ils", label: "iterated local search", hint: "best quality — finds the optimum most reliably" },
  { id: "sa", label: "simulated annealing", hint: "good quality, faster than ils" },
  { id: "lahc", label: "late acceptance", hint: "consistent results, slower" },
];

function SearchOption(props: {
  label: string;
  hint: string;
  disabled: boolean;
  checked: boolean;
  onCheck: (_on: boolean) => void;
  max: number;
  onMax: (_max: number) => void;
}) {
  return (
    <div class="flex items-center gap-2 font-mono text-sm text-neutral-300">
      <label
        class="flex items-center gap-1.5 w-40 select-none"
        classList={{ "opacity-40": props.disabled, "cursor-pointer": !props.disabled }}
      >
        <input
          type="checkbox"
          class="accent-neutral-400"
          checked={props.checked}
          disabled={props.disabled}
          onChange={(e) => props.onCheck(e.currentTarget.checked)}
        />
        {props.label}
      </label>
      <Show when={props.checked}>
        <span class="text-neutral-500">at most</span>
        <input
          type="number"
          class="bg-neutral-800 border border-neutral-600 text-neutral-100 px-2 py-0.5 w-16"
          value={props.max}
          min={1}
          max={100}
          onInput={(e) => {
            const max = parseInt(e.currentTarget.value);
            if (max >= 1) props.onMax(max);
          }}
          onBlur={(e) => (e.currentTarget.value = String(props.max))}
        />
      </Show>
      <span class="text-xs text-neutral-500">{props.hint}</span>
    </div>
  );
}

export default function GenerateView() {
  // Nothing chosen means the best layout, whichever that is at the moment.
  const [chosenBase, setChosenBase] = createSignal<string | null>(null);
  const baseLayout = createMemo(
    () => appStore.layouts.find((l) => l.name === chosenBase()) ?? appStore.layouts[0],
  );
  const baseName = () => baseLayout()?.name ?? "";
  // Pins are characters of the base layout, so they don't carry over to another one.
  const setBaseName = (name: string) => {
    if (name !== baseName()) setPinnedChars(new Set<string>());
    setChosenBase(name);
  };

  const [wantsRules, setWantsRules] = createSignal(false);
  const [wantsSwaps, setWantsSwaps] = createSignal(false);
  const [maxRules, setMaxRules] = createSignal(DEFAULT_MAX_RULES);
  const [maxSwaps, setMaxSwaps] = createSignal(DEFAULT_MAX_SWAPS);
  const hasDeadKeys = () => (baseLayout()?.rules.dead.length ?? 0) > 0;
  const hasMagicKeys = () => (baseLayout()?.rules.magic.length ?? 0) > 0;
  const searchesRules = () => wantsRules() && hasMagicKeys() && !hasDeadKeys();
  const searchesSwaps = () => wantsSwaps() && !hasDeadKeys();
  const usesAlgorithm = () =>
    !searchesRules() && !searchesSwaps() && (baseLayout()?.rules.chiral.length ?? 0) === 0;

  const [countStr, setCountStr] = createSignal<string | null>(null);
  const defaultCount = () =>
    searchesRules() || searchesSwaps() ? DEFAULT_COUNT_WITH_SEARCH : DEFAULT_COUNT;
  const count = () => {
    const n = parseInt(countStr() ?? "");
    return isNaN(n) ? defaultCount() : Math.max(1, n);
  };
  const [visibleCount, setVisibleCount] = createSignal(10);
  const [pinnedChars, setPinnedChars] = createSignal<Set<string>>(new Set());
  const [algorithm, setAlgorithm] = createSignal("ils");

  const pins = createMemo(() => [...pinnedChars()].join(""));

  function togglePin(char: string) {
    setPinnedChars((prev) => {
      const next = new Set(prev);
      if (next.has(char)) next.delete(char);
      else next.add(char);
      return next;
    });
  }
  const [running, setRunning] = createSignal(false);
  const [cancelling, setCancelling] = createSignal(false);
  const [wasCancelled, setWasCancelled] = createSignal(false);
  const [progress, setProgress] = createSignal<{ done: number; total: number } | null>(null);
  const [results, setResults] = createSignal<Layout[]>([]);
  // Whether the shown results have rules of their own.
  const [foundRules, setFoundRules] = createSignal(false);
  const [saveStates, setSaveStates] = createSignal<SaveState[]>([]);
  const [expanded, setExpanded] = createSignal<number | null>(null);
  // The stats of the results are for the language and weights at this version of the data.
  let resultsVersion = 0;

  /** Results keep their order, since that's how they are saved. */
  async function updateResults() {
    const version = dataVersion();
    if (running() || results().length === 0 || version === resultsVersion) return;
    resultsVersion = version;
    try {
      const updated = await analyzeGenerated();
      if (running() || version !== dataVersion()) return;
      setError("");
      // Unchanged ones stay the same objects, so typing a name isn't interrupted
      setResults((prev) =>
        updated.map((l, i) => (l.stats.score === prev[i]?.stats.score ? prev[i] : l)),
      );
    } catch (e) {
      setError(`These results still have the stats from before the last change: ${e}`);
    }
  }
  createEffect(on(dataVersion, updateResults, { defer: true }));
  const [error, setError] = createSignal("");

  onMount(() => {
    const unlisteners = [
      listen<{ done: number; total: number }>("generate-progress", (e) => setProgress(e.payload)),
      // A single done event carries the results; `cancelled: true` means the run
      // was stopped early and these are the (still valid) partial results.
      listen<{ results: Layout[]; cancelled: boolean; error?: string }>("generate-done", (e) => {
        setResults(e.payload.results);
        setSaveStates(e.payload.results.map(() => ({ name: "", savedAs: null })));
        setWasCancelled(e.payload.cancelled);
        if (e.payload.error) setError(e.payload.error);
        setVisibleCount(10);
        setRunning(false);
        setCancelling(false);
        setProgress(null);
        setExpanded(null);
        // The language can have changed while it was running
        updateResults();
      }),
    ];
    onCleanup(() => unlisteners.forEach((u) => u.then((unlisten) => unlisten())));
  });

  async function handleGenerate() {
    setRunning(true);
    setCancelling(false);
    setWasCancelled(false);
    setResults([]);
    setProgress({ done: 0, total: count() });
    setError("");
    setFoundRules(searchesRules() || searchesSwaps());
    resultsVersion = dataVersion();

    try {
      await startGenerate({
        baseLayout: baseName(),
        count: count(),
        pins: pins(),
        algorithm: algorithm(),
        maxRules: searchesRules() ? maxRules() : null,
        maxSwaps: searchesSwaps() ? maxSwaps() : null,
      });
    } catch (e) {
      setError(String(e));
      setRunning(false);
      setCancelling(false);
      setProgress(null);
    }
  }

  // The run keeps going until the current batch finishes; the UI stays in a
  // "cancelling" state until the backend's done event arrives.
  async function handleCancel() {
    setCancelling(true);
    await cancelGenerate().catch((e) => setError(String(e)));
  }

  function updateSaveName(i: number, name: string) {
    setSaveStates((prev) => prev.map((s, idx) => (idx === i ? { ...s, name } : s)));
  }

  async function handleSave(i: number) {
    try {
      const { name } = await saveGeneratedLayout(i, saveStates()[i].name);
      setError("");
      setSaveStates((prev) => prev.map((s, idx) => (idx === i ? { ...s, savedAs: name } : s)));
    } catch (e) {
      setError(String(e));
    }
  }

  return (
    <div class="flex-1 min-h-0 overflow-y-auto flex flex-col gap-4 max-w-3xl">
      <h1 class="text-lg font-mono text-neutral-300">Generate / Improve</h1>

      {/* ── Form ──────────────────────────────────────────────── */}
      <div class="border border-neutral-700 p-4 flex flex-col gap-4">
        {/* Base layout */}
        <div class="flex items-center gap-3">
          <label class="text-sm text-neutral-400 font-mono w-28 shrink-0">Based on</label>
          <LayoutSearch value={baseName()} onSelect={setBaseName} />
          <span class="text-xs text-neutral-400 font-mono">
            {baseName()}
            {chosenBase() === null ? " (the best one)" : ""}
          </span>
        </div>

        {/* Count */}
        <div class="flex items-center gap-3">
          <label class="text-sm text-neutral-400 font-mono w-28 shrink-0">Count</label>
          <input
            type="number"
            class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-sm px-2 py-1 w-28"
            value={countStr() ?? defaultCount()}
            min={1}
            onInput={(e) => setCountStr(e.currentTarget.value || null)}
            onBlur={(e) => (e.currentTarget.value = String(count()))}
          />
        </div>

        {/* Rules */}
        <div class="flex items-start gap-3">
          <label class="text-sm text-neutral-400 font-mono w-28 shrink-0">Search for</label>
          <div class="flex flex-col gap-1.5">
            <SearchOption
              label="magic rules"
              hint={hasMagicKeys() ? "not counting repeats" : "this layout has no magic key"}
              disabled={!hasMagicKeys() || hasDeadKeys()}
              checked={searchesRules()}
              onCheck={setWantsRules}
              max={maxRules()}
              onMax={setMaxRules}
            />
            <SearchOption
              label="adaptive swaps"
              hint=""
              disabled={hasDeadKeys()}
              checked={searchesSwaps()}
              onCheck={setWantsSwaps}
              max={maxSwaps()}
              onMax={setMaxSwaps}
            />
            <div class="text-xs text-neutral-500">
              {hasDeadKeys()
                ? "Searching doesn't work with dead keys yet."
                : "Otherwise the results keep the rules of the base layout."}
            </div>
          </div>
        </div>

        {/* Algorithm */}
        <div class="flex items-center gap-3" classList={{ hidden: !usesAlgorithm() }}>
          <label class="text-sm text-neutral-400 font-mono w-28 shrink-0">Algorithm</label>
          <Dropdown value={algorithm()} onChange={setAlgorithm}>
            <For each={ALGORITHMS}>{(a) => <option value={a.id}>{a.label}</option>}</For>
          </Dropdown>
          <span class="text-xs text-neutral-500">
            {ALGORITHMS.find((a) => a.id === algorithm())?.hint}
          </span>
        </div>

        {/* Pins — click keys on the visual keyboard to pin them */}
        <div class="flex items-start gap-3">
          <label class="text-sm text-neutral-400 font-mono w-28 shrink-0 pt-1">Pins</label>
          <div class="flex flex-col gap-2">
            <div class="text-xs text-neutral-500">
              Click keys to pin them. Pinned keys (⚑) won't move during generation.
            </div>
            <Show when={baseLayout()}>
              {(bl) => (
                <div class="w-96">
                  <KeyboardDisplay
                    keys={bl().keys}
                    keyboard={bl().keyboard}
                    shape={bl().shape}
                    heatmap={bl().key_usage}
                    interactive={true}
                    pinned={pinnedChars()}
                    onKeyClick={(ch) => togglePin(ch)}
                  />
                </div>
              )}
            </Show>
            <Show when={pinnedChars().size > 0}>
              <div class="flex items-center gap-2 text-xs font-mono text-neutral-400">
                <span>Pinned:</span>
                <span class="text-neutral-200">{[...pinnedChars()].join(" ")}</span>
                <button
                  class="border border-neutral-600 px-1.5 py-0.5 hover:bg-neutral-700 text-neutral-400"
                  onClick={() => setPinnedChars(new Set())}
                >
                  clear
                </button>
              </div>
            </Show>
          </div>
        </div>

        {/* Buttons */}
        <div class="flex gap-3 pt-1">
          <button
            class="border border-neutral-500 font-mono text-sm px-5 py-1.5 hover:bg-neutral-700 disabled:opacity-40"
            disabled={running()}
            onClick={handleGenerate}
          >
            {running() ? "Running…" : "Generate"}
          </button>
          <Show when={running()}>
            <button
              class="border border-red-700 text-red-400 font-mono text-sm px-5 py-1.5 hover:bg-red-900 disabled:opacity-40"
              disabled={cancelling()}
              onClick={handleCancel}
            >
              {cancelling() ? "Cancelling…" : "Cancel"}
            </button>
          </Show>
        </div>
      </div>

      <Show when={error()}>
        <div class="text-red-400 text-sm font-mono">{error()}</div>
      </Show>

      <Show when={wasCancelled() && results().length === 0}>
        <div class="text-yellow-500 text-sm font-mono">
          Cancelled before any layouts were finished.
        </div>
      </Show>

      {/* ── Progress ───────────────────────────────────────── */}
      <Show when={running() && progress()}>
        {(p) => (
          <div class="border border-neutral-700 p-4 font-mono text-sm text-neutral-400 flex flex-col gap-2">
            <div>
              Optimizing… {p().done} / {p().total}
            </div>
            <div class="h-1 bg-neutral-700 w-full">
              <div
                class="h-1 bg-neutral-400 transition-all"
                style={{
                  width: `${Math.min(100, (p().done / p().total) * 100).toFixed(1)}%`,
                }}
              />
            </div>
          </div>
        )}
      </Show>

      {/* ── Results ───────────────────────────────────────────── */}
      <Show when={results().length > 0}>
        <div class="flex flex-col gap-1">
          <div class="text-xs text-neutral-500 font-mono uppercase tracking-widest mb-1">
            Results — top {results().length}
            <Show when={wasCancelled()}>
              <span class="text-yellow-500 normal-case tracking-normal ml-2">
                (cancelled — showing what was generated)
              </span>
            </Show>
          </div>

          <For each={results().slice(0, visibleCount())}>
            {(layout, i) => {
              const save = () => saveStates()[i()];
              return (
                <div class="border border-neutral-700 p-3 flex flex-col gap-3">
                  <div class="flex items-baseline gap-3 font-mono text-sm">
                    <span class="text-neutral-500 w-5 text-right shrink-0">#{i() + 1}</span>
                    <span class="text-neutral-300">score: {layout.stats.score.toFixed(5)}</span>
                    <span class="text-neutral-500 text-xs">
                      sfb: {layout.stats.sfb.toFixed(3)}%
                    </span>
                    <button
                      class="ml-auto border border-neutral-600 text-xs font-mono px-2 py-0.5 hover:bg-neutral-700"
                      onClick={() => setExpanded((prev) => (prev === i() ? null : i()))}
                    >
                      {expanded() === i() ? "▲ hide" : "▼ stats"}
                    </button>
                  </div>

                  <div class="pl-8 w-96">
                    <KeyboardDisplay
                      keys={layout.keys}
                      keyboard={layout.keyboard}
                      shape={layout.shape}
                      heatmap={layout.key_usage}
                    />
                  </div>
                  <Show when={foundRules() || expanded() === i()}>
                    <div class="pl-8">
                      <RuleList rules={layout.rules} />
                    </div>
                  </Show>

                  <Show when={expanded() === i()}>
                    <div class="pl-8 flex flex-col gap-4">
                      <AnalyzeStatColumns stats={layout.stats} />
                      <FingerStats stats={layout.stats} />
                    </div>
                  </Show>

                  <div class="pl-8 flex items-center gap-2">
                    <Show
                      when={!save()?.savedAs}
                      fallback={
                        <span class="text-xs font-mono text-neutral-400">
                          Saved as <span class="text-neutral-200">{save()?.savedAs}</span>
                        </span>
                      }
                    >
                      <label class="text-xs text-neutral-500 font-mono shrink-0">Save as</label>
                      <input
                        class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-xs px-2 py-0.5 w-44"
                        placeholder={layout.name}
                        value={save()?.name ?? ""}
                        onInput={(e) => updateSaveName(i(), e.currentTarget.value)}
                      />
                      <button
                        class="border border-neutral-600 font-mono text-xs px-3 py-0.5 hover:bg-neutral-700"
                        onClick={() => handleSave(i())}
                      >
                        Save
                      </button>
                    </Show>
                  </div>
                </div>
              );
            }}
          </For>

          <Show when={visibleCount() < results().length}>
            <button
              class="border border-neutral-700 font-mono text-sm px-4 py-2 hover:bg-neutral-800 text-neutral-400 mt-1"
              onClick={() => setVisibleCount((n) => Math.min(n + 40, results().length))}
            >
              Show more ({results().length - visibleCount()} remaining)
            </button>
          </Show>
        </div>
      </Show>
    </div>
  );
}
