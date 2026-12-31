import { createEffect, createMemo, createSignal, For, Index, onCleanup, onMount, Show } from "solid-js";
import { listen } from "@tauri-apps/api/event";
import { appStore, refreshStore } from "../store";
import Dropdown from "../components/Dropdown";
import { setLanguage, loadAllCorpora, loadCorpus, lookupNgram, textDir } from "../api";
import type { NgramResult, Skipped } from "../types";

export default function LanguageView() {
  // One language, or more than one with a share for each
  const [pending, setPending] = createSignal<[string, number][]>([["english", 1]]);
  const isMix = () => pending().length > 1;
  const totalShare = () => pending().reduce((sum, [, share]) => sum + share, 0);
  const [mixName, setMixName] = createSignal("");
  const [langWarning, setLangWarning] = createSignal<string | null>(null);
  const [settingLang, setSettingLang] = createSignal(false);
  const [langError, setLangError] = createSignal("");
  const [sourceDir, setSourceDir] = createSignal("");
  onMount(() => textDir().then(setSourceDir));
  // Follow switches made from the Layouts view, but keep a mix that is being set up when something
  // else is refreshed.
  const current = createMemo(() => JSON.stringify(appStore.language.languages));
  createEffect(() => {
    const languages: [string, number][] = JSON.parse(current());
    if (languages.length > 0) setPending(languages);
  });

  const updatePending = (i: number, change: Partial<{ name: string; share: number }>) =>
    setPending((prev) =>
      prev.map(([name, share], idx) =>
        idx === i ? [change.name ?? name, change.share ?? share] : [name, share],
      ),
    );
  const unusedLanguage = () =>
    appStore.languages.find((l) => !pending().some(([name]) => name === l));

  const [loadLang, setLoadLang] = createSignal("");
  const [rawFlag, setRawFlag] = createSignal(false);
  const [loadMsg, setLoadMsg] = createSignal<string | null>(null);
  const [loadError, setLoadError] = createSignal<string | null>(null);
  const [loadRunning, setLoadRunning] = createSignal(false);
  const [loadFailed, setLoadFailed] = createSignal<Skipped[]>([]);
  const [loadProgress, setLoadProgress] = createSignal("");
  onMount(() => {
    const unlisten = listen<string>("corpus-progress", (e) => setLoadProgress(e.payload));
    onCleanup(() => unlisten.then((u) => u()));
  });

  const [ngramInput, setNgramInput] = createSignal("");
  const [ngramResult, setNgramResult] = createSignal<NgramResult | null>(null);
  const [ngramError, setNgramError] = createSignal("");

  async function handleSetLanguage(saveAs: string | null) {
    setSettingLang(true);
    setLangError("");
    setLangWarning(null);
    try {
      const warning = await setLanguage(pending(), saveAs);
      setLangWarning(warning);
      setMixName("");
      await refreshStore();
    } catch (e) {
      setLangError(String(e));
    } finally {
      setSettingLang(false);
    }
  }

  async function load(work: () => Promise<string>) {
    setLoadRunning(true);
    setLoadMsg(null);
    setLoadError(null);
    setLoadFailed([]);
    setLoadProgress("");
    try {
      setLoadMsg(await work());
      await refreshStore();
    } catch (e) {
      setLoadError(String(e));
    } finally {
      setLoadRunning(false);
    }
  }

  function handleLoad() {
    const lang = loadLang().trim();
    if (lang) load(() => loadCorpus(lang, rawFlag()));
  }

  function handleLoadAll() {
    load(async () => {
      const { loaded, failed } = await loadAllCorpora(rawFlag());
      setLoadFailed(failed);
      return loaded.length > 0
        ? `Saved data for ${loaded.join(", ")}.`
        : "No language has both a corpus config and text.";
    });
  }

  async function handleNgramLookup() {
    // Not trimmed: a space is a valid character to look up.
    const ng = ngramInput();
    setNgramError("");
    setNgramResult(null);
    if (!ng) return;
    if (Array.from(ng).length > 3) {
      setNgramError(`Ngram length ${Array.from(ng).length} is not supported (max 3).`);
      return;
    }
    try {
      const result = await lookupNgram(ng);
      setNgramResult(result);
    } catch (e) {
      setNgramError(String(e));
    }
  }

  return (
    <div class="flex-1 min-h-0 overflow-y-auto flex flex-col gap-6 max-w-2xl">
      <h1 class="text-lg font-mono text-neutral-300">Language</h1>

      {/* ── Current language ─────────────────────────────── */}
      <section class="border border-neutral-700 p-4 flex flex-col gap-3">
        <div class="text-xs text-neutral-500 uppercase tracking-widest">Current Language</div>
        <div class="flex items-center gap-3">
          <span class="font-mono text-neutral-100 text-base">{appStore.language.description}</span>
          <span class="font-mono text-xs text-neutral-500">
            sfr: {appStore.language.sfr.toFixed(2)}%
          </span>
        </div>
        <div class="flex flex-col gap-2">
          <Index each={pending()}>
            {(language, i) => (
              <div class="flex gap-2 items-center font-mono text-sm">
                <Dropdown value={language()[0]} onChange={(name) => updatePending(i, { name })}>
                  <For each={appStore.languages}>
                    {(lang) => (
                      <option value={lang} selected={lang === language()[0]}>
                        {lang}
                      </option>
                    )}
                  </For>
                </Dropdown>
                <Show when={isMix()}>
                  <input
                    type="number"
                    class="bg-neutral-800 border border-neutral-600 text-neutral-100 px-2 py-1 w-20"
                    value={language()[1]}
                    min={0}
                    step="any"
                    onChange={(e) => updatePending(i, { share: parseFloat(e.currentTarget.value) || 0 })}
                  />
                  <span class="text-xs text-neutral-500 w-14 text-right">
                    {((language()[1] / (totalShare() || 1)) * 100).toFixed(1)}%
                  </span>
                  <button
                    class="text-neutral-500 hover:text-neutral-200 px-1"
                    title="Remove from the mix"
                    onClick={() => setPending((prev) => prev.filter((_, idx) => idx !== i))}
                  >
                    ✕
                  </button>
                </Show>
              </div>
            )}
          </Index>
        </div>
        <div class="flex gap-2 items-center flex-wrap">
          <button
            class="border border-neutral-500 font-mono text-sm px-3 py-1 hover:bg-neutral-700 disabled:opacity-40"
            disabled={settingLang()}
            onClick={() => handleSetLanguage(null)}
          >
            {settingLang() ? "Switching…" : isMix() ? "Use mix" : "Set Language"}
          </button>
          <button
            class="border border-neutral-700 font-mono text-sm px-3 py-1 hover:bg-neutral-700 disabled:opacity-40"
            disabled={!unusedLanguage()}
            onClick={() => setPending((prev) => [...prev, [unusedLanguage()!, 1]])}
          >
            + mix with another
          </button>
          <Show when={isMix()}>
            <input
              class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-sm px-2 py-1 w-40"
              placeholder="name to save it as"
              value={mixName()}
              onInput={(e) => setMixName(e.currentTarget.value)}
            />
            <button
              class="border border-neutral-500 font-mono text-sm px-3 py-1 hover:bg-neutral-700 disabled:opacity-40"
              disabled={settingLang() || !mixName().trim()}
              onClick={() => handleSetLanguage(mixName().trim())}
            >
              Save mix
            </button>
          </Show>
        </div>
        <Show when={isMix()}>
          <div class="text-xs text-neutral-500">
            Each number is how much of the typed characters is in that language. A mix is gone after
            a restart unless you save it.
          </div>
        </Show>
        <Show when={langWarning()}>
          <div class="text-xs font-mono text-yellow-500">{langWarning()}</div>
        </Show>
        <Show when={langError()}>
          <div class="text-xs font-mono text-red-400">{langError()}</div>
        </Show>
      </section>

      {/* ── Load corpus ───────────────────────────────────── */}
      <section class="border border-neutral-700 p-4 flex flex-col gap-3">
        <div class="text-xs text-neutral-500 uppercase tracking-widest">Load Corpus</div>
        <div class="text-xs text-neutral-500">
          Makes language data with the corpus config of that name, and switches to it. Most configs
          use the text files in{" "}
          <span class="font-mono text-neutral-400">{sourceDir()}/&lt;language&gt;/</span>. With raw,
          the text is used as it is and the language stays the same.
        </div>

        <div class="flex gap-2 items-center flex-wrap">
          <input
            class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-sm px-2 py-1 w-40"
            placeholder="language name"
            value={loadLang()}
            onInput={(e) => setLoadLang(e.currentTarget.value)}
            onKeyDown={(e) => e.key === "Enter" && handleLoad()}
          />
          <label class="flex items-center gap-1.5 font-mono text-sm text-neutral-300 cursor-pointer select-none">
            <input
              type="checkbox"
              class="accent-neutral-400"
              checked={rawFlag()}
              onChange={(e) => setRawFlag(e.currentTarget.checked)}
            />
            raw
          </label>
          <button
            class="border border-neutral-500 font-mono text-sm px-3 py-1 hover:bg-neutral-700 disabled:opacity-40"
            disabled={loadRunning()}
            onClick={handleLoad}
          >
            {loadRunning() ? `Processing ${loadProgress()}…` : "Load"}
          </button>
          <button
            class="border border-neutral-700 font-mono text-sm px-3 py-1 hover:bg-neutral-700 disabled:opacity-40"
            disabled={loadRunning()}
            title="Makes the data of every language that has a corpus config and text"
            onClick={handleLoadAll}
          >
            Load all
          </button>
        </div>

        <Show when={loadMsg()}>
          <div class="text-xs font-mono text-neutral-400 border border-neutral-700 px-2 py-1">
            {loadMsg()}
          </div>
        </Show>
        <Show when={loadFailed().length > 0}>
          <details class="text-xs font-mono text-neutral-500">
            <summary class="cursor-pointer">{loadFailed().length} languages weren't loaded</summary>
            <For each={loadFailed()}>
              {(f) => (
                <div class="break-words">
                  <span class="text-neutral-300">{f.name}</span>: {f.error}
                </div>
              )}
            </For>
          </details>
        </Show>
        <Show when={loadError()}>
          <div class="text-xs font-mono text-red-400">{loadError()}</div>
        </Show>
      </section>

      {/* ── Ngram lookup ──────────────────────────────────── */}
      <section class="border border-neutral-700 p-4 flex flex-col gap-3">
        <div class="text-xs text-neutral-500 uppercase tracking-widest">Ngram Lookup</div>
        <div class="text-xs text-neutral-500">
          Enter 1–3 characters. Bigrams also show skipgram frequencies.
        </div>

        <div class="flex gap-2 items-center">
          <input
            class="bg-neutral-800 border border-neutral-600 text-neutral-100 font-mono text-sm px-2 py-1 w-24"
            placeholder="th"
            maxLength={3}
            value={ngramInput()}
            onInput={(e) => setNgramInput(e.currentTarget.value)}
            onKeyDown={(e) => e.key === "Enter" && handleNgramLookup()}
          />
          <button
            class="border border-neutral-500 font-mono text-sm px-3 py-1 hover:bg-neutral-700"
            onClick={handleNgramLookup}
          >
            Lookup
          </button>
        </div>

        <Show when={ngramError()}>
          <div class="text-xs font-mono text-red-400">{ngramError()}</div>
        </Show>

        <Show when={ngramResult()} keyed>
          {(result) => (
            <div class="border border-neutral-700 p-3 font-mono text-sm flex flex-col gap-1">
              {result.kind === "unigram" && (
                <div class="flex gap-3">
                  <span class="text-neutral-400">"{result.char}"</span>
                  <span>{result.percent.toFixed(3)}%</span>
                </div>
              )}
              {result.kind === "bigram" && (
                <>
                  <div class="flex gap-3">
                    <span class="text-neutral-400">
                      "{result.bigram}" + "{result.rev}" (bigram)
                    </span>
                    <span>{result.total.toFixed(3)}%</span>
                  </div>
                  <div class="flex gap-3 pl-4 text-neutral-400">
                    <span>"{result.bigram}"</span>
                    <span>{result.fwd.toFixed(3)}%</span>
                  </div>
                  <div class="flex gap-3 pl-4 text-neutral-400">
                    <span>"{result.rev}"</span>
                    <span>{result.bwd.toFixed(3)}%</span>
                  </div>
                  <div class="flex gap-3 mt-1">
                    <span class="text-neutral-400">
                      "{result.bigram}" + "{result.rev}" (skipgram)
                    </span>
                    <span>{result.skipTotal.toFixed(3)}%</span>
                  </div>
                  <div class="flex gap-3 pl-4 text-neutral-400">
                    <span>"{result.bigram}"</span>
                    <span>{result.skipFwd.toFixed(3)}%</span>
                  </div>
                  <div class="flex gap-3 pl-4 text-neutral-400">
                    <span>"{result.rev}"</span>
                    <span>{result.skipBwd.toFixed(3)}%</span>
                  </div>
                </>
              )}
              {result.kind === "trigram" && (
                <div class="flex gap-3">
                  <span class="text-neutral-400">"{result.trigram}"</span>
                  <span>{result.percent.toFixed(3)}%</span>
                </div>
              )}
            </div>
          )}
        </Show>
      </section>
    </div>
  );
}
