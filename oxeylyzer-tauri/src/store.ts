import { createSignal } from "solid-js";
import { createStore } from "solid-js/store";
import { listLayouts, listLanguages, currentLanguage, getCharFrequencies } from "./api";
import type { Language, Layout, Skipped } from "./types";

export type HeatScheme = "original" | "playground" | "v2";
export const [heatScheme, setHeatScheme] = createSignal<HeatScheme>("playground");

/** Bumped after every store refresh, so views showing computed stats re-fetch them. */
export const [dataVersion, setDataVersion] = createSignal(0);

/** A backend problem shown in the app-wide banner. */
export const [backendError, setBackendError] = createSignal<string | null>(null);

type AppStore = {
  layouts: Layout[];
  /** Layouts that couldn't be loaded or analyzed */
  skipped: Skipped[];
  languages: string[];
  language: Language;
  /** char → frequency percent (0–100), for coloring keys that aren't analyzed yet */
  charFrequencies: Record<string, number>;
};

export const [appStore, setAppStore] = createStore<AppStore>({
  layouts: [],
  skipped: [],
  languages: [],
  language: { description: "", languages: [], sfr: 0, included: [] },
  charFrequencies: {},
});

/**
 * Refreshes store data in place, so mounted views keep their local state
 * (generation results, comparisons, …) across the refresh.
 */
export async function refreshStore(): Promise<void> {
  try {
    await fetchStore();
  } catch (e) {
    setBackendError(`Refreshing data failed: ${e}`);
  }
}

export async function fetchStore(): Promise<void> {
  const [{ layouts, skipped }, languages, language, freqList] = await Promise.all([
    listLayouts(),
    listLanguages(),
    currentLanguage(),
    getCharFrequencies(),
  ]);

  const charFrequencies: Record<string, number> = {};
  for (const { char, percent } of freqList) {
    charFrequencies[char] = percent;
  }

  setAppStore({
    layouts,
    skipped,
    languages,
    language,
    charFrequencies,
  });
  setDataVersion((v) => v + 1);
}
