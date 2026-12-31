import { invoke } from "@tauri-apps/api/core";
import type {
  Layout,
  BigramEntry,
  TrigramEntry,
  NgramResult,
  Language,
  Skipped,
} from "./types";

export async function backendStatus(): Promise<{ ready: boolean; error: string | null }> {
  return invoke("backend_status");
}

export async function listLayouts(): Promise<{ layouts: Layout[]; skipped: Skipped[] }> {
  return invoke("list_layouts");
}

export async function listLanguages(): Promise<string[]> {
  return invoke("list_languages");
}

export async function currentLanguage(): Promise<Language> {
  return invoke("current_language");
}

export async function listLayoutLanguages(): Promise<string[]> {
  return invoke("list_layout_languages");
}

export async function includeLayouts(languages: string[]): Promise<void> {
  return invoke("include_layouts", { languages });
}

export async function reload(): Promise<void> {
  return invoke("reload");
}

export async function textDir(): Promise<string> {
  return invoke("text_dir");
}

export async function analyzeLayout(name: string): Promise<Layout> {
  return invoke("analyze_layout", { name });
}

export async function getBigrams(
  name: string,
  category: string,
  count: number,
  keys?: string,
  disabledIndices?: number[],
): Promise<BigramEntry[]> {
  return invoke("get_bigrams", { name, category, count, keys, disabledIndices });
}

export async function getTrigrams(
  name: string,
  category: string,
  count: number,
  keys?: string,
  disabledIndices?: number[],
): Promise<TrigramEntry[]> {
  return invoke("get_trigrams", { name, category, count, keys, disabledIndices });
}

export async function getCharFrequencies(): Promise<{ char: string; percent: number }[]> {
  return invoke("get_char_frequencies");
}

/** More than one language is a mix. Returns a warning, if there is one. */
export async function setLanguage(
  languages: [string, number][],
  saveAs: string | null = null,
): Promise<string | null> {
  return invoke("set_language", { languages, saveAs });
}

export async function lookupNgram(ngram: string): Promise<NgramResult> {
  return invoke("lookup_ngram", { ngram });
}

export async function loadCorpus(language: string, raw: boolean): Promise<string> {
  return invoke("load_corpus", { language, raw });
}

export async function loadAllCorpora(
  raw: boolean,
): Promise<{ loaded: string[]; failed: Skipped[] }> {
  return invoke("load_all_corpora", { raw });
}

export async function startGenerate(options: {
  baseLayout: string;
  count: number;
  pins: string;
  algorithm: string;
  /** Limits to search for magic rules or adaptive swaps with, or null to keep them */
  maxRules: number | null;
  maxSwaps: number | null;
}): Promise<void> {
  return invoke("start_generate", options);
}

export async function cancelGenerate(): Promise<void> {
  return invoke("cancel_generate");
}

export async function getLayoutDetail(name: string): Promise<Record<string, unknown>> {
  return invoke("get_layout_detail", { name });
}

export async function saveLayoutEdit(dofJson: unknown, originalName: string): Promise<void> {
  return invoke("save_layout_edit", { dofJson, originalName });
}

export async function deleteLayout(name: string): Promise<void> {
  return invoke("delete_layout", { name });
}

export async function saveCustomLayout(
  baseName: string,
  keys: string,
  newName: string,
): Promise<string> {
  return invoke("save_custom_layout", { baseName, keys, newName });
}

/** The results of the last generation with the current language and weights. */
export async function analyzeGenerated(): Promise<Layout[]> {
  return invoke("analyze_generated");
}

/** Saves a result of the last generation. Without a name, it gets the default one. */
export async function saveGeneratedLayout(index: number, newName: string): Promise<string> {
  return invoke("save_generated_layout", { index, newName });
}

export type WeightsDto = {
  lateral_penalty: number;
  sfbs: number;
  skbs: number;
  sfs: number;
  stretches: number;
  pinky_ring_bigrams: number;
  inrolls: number;
  outrolls: number;
  onehands: number;
  alternates: number;
  alternates_sfs: number;
  redirects: number;
  redirects_sfs: number;
  bad_redirects: number;
  bad_redirects_sfs: number;
  finger_weights: {
    lp: number;
    lr: number;
    lm: number;
    li: number;
    lt: number;
    rt: number;
    ri: number;
    rm: number;
    rr: number;
    rp: number;
  };
  off_home: WeightPerFinger;
  bottom_row: WeightPerFinger;
};

export type WeightPerFinger = {
  pinky: number;
  ring: number;
  middle: number;
  index: number;
  thumb: number;
};

export type ConfigDto = {
  corpus: string;
  layouts: string[];
  corpus_configs: string;
  trigram_precision: number;
  max_cores: number;
  weights: WeightsDto;
};

export async function getConfig(): Promise<ConfigDto> {
  return invoke("get_config");
}

export async function setConfig(configDto: ConfigDto): Promise<void> {
  return invoke("set_config", { configDto });
}

export async function getDefaults(): Promise<ConfigDto> {
  return invoke("get_defaults");
}

export async function analyzeCustom(
  name: string,
  keys: string,
  disabledIndices: number[],
): Promise<Layout> {
  return invoke("analyze_custom", { name, keys, disabledIndices });
}

export async function listWeightPresets(): Promise<string[]> {
  return invoke("list_weight_presets");
}

export async function saveWeightPreset(name: string, weights: WeightsDto): Promise<void> {
  return invoke("save_weight_preset", { name, weights });
}

export async function loadWeightPreset(name: string): Promise<WeightsDto> {
  return invoke("load_weight_preset", { name });
}

export type Session = {
  view: string;
  lastLayout: string | null;
  heatScheme?: string | null;
};

export async function getSession(): Promise<Session> {
  return invoke("get_session");
}

export async function setSession(session: Session): Promise<void> {
  return invoke("set_session", { session });
}
