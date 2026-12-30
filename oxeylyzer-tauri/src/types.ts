export type LayoutStats = {
  sfb: number;
  skb: number;
  dsfb: number;
  fspeed: number;
  finger_speed: number[];
  /** per-finger usage as % of all keystrokes, LP..RP order */
  finger_usage: number[];
  /** per finger, LP..RP order */
  off_home: number[];
  bottom_row: number[];
  stretches: number;
  scissors: number;
  lsbs: number;
  pinky_ring: number;
  score: number;
  inrolls: number;
  outrolls: number;
  onehands: number;
  alternates: number;
  alternates_sfs: number;
  redirects: number;
  redirects_sfs: number;
  bad_redirects: number;
  bad_redirects_sfs: number;
  bad_sfbs: number;
  sfts: number;
};

/** [x, y, width, height] physical key geometry from the backend */
export type PhysKey = [number, number, number, number];

/** How much the rules of a layout are used, all in % of the typed characters. */
export type RuleUsage = {
  magic: {
    key: string;
    label: string;
    usage: number;
    /** [previous character, output, usage] */
    rules: [string, string, number][];
    repeats: [string, number][];
  }[];
  dead: {
    key: string;
    label: string;
    usage: number;
    /** [keys after the dead key, output, usage] */
    sequences: [string[], string, number][];
  }[];
  adaptive: { after: string; swaps: [string[], number][] }[];
  chiral: { letter: string; left: number; right: number; default_hand: "left" | "right" }[];
  untypable: [string, number][];
};

export type Layout = {
  name: string;
  /** One character per key. Use `typedChar` for what a key types. */
  keys: string;
  /** What the right keys of letters with a key on both hands type */
  chiral: string[];
  /** How often each key is pressed, in % */
  key_usage: number[];
  rules: RuleUsage;
  board: string;
  fingering_name?: string;
  stats: LayoutStats;
  /** Physical key positions — flat array, same order as `keys` */
  keyboard: PhysKey[];
  /** Keys per row */
  shape: number[];
};

/** The right key of a letter with a key on both hands has a private character of its own. */
export function typedChar(key: string, chiral: string[] = []): string {
  return chiral[(key.codePointAt(0) ?? 0) - 0xe000] ?? key;
}

/** Something that couldn't be loaded or analyzed. */
export type Skipped = { name: string; error: string };

export type Language = {
  description: string;
  /** With their shares */
  languages: [string, number][];
  sfr: number;
  /** Other languages of which the layouts are included */
  included: string[];
};

export type BigramEntry = {
  bigram: string;
  percent: number;
};

export type TrigramEntry = {
  trigram: string;
  percent: number;
};

export type NgramResult =
  | { kind: "unigram"; char: string; percent: number }
  | {
      kind: "bigram";
      bigram: string;
      rev: string;
      total: number;
      fwd: number;
      bwd: number;
      skipTotal: number;
      skipFwd: number;
      skipBwd: number;
    }
  | { kind: "trigram"; trigram: string; percent: number };

export type BigramTab = "sfbs" | "fspeed" | "scissors" | "lsbs" | "pinky-ring" | "stretches";

export type TrigramTab = "inrolls" | "outrolls" | "onehands" | "alternates" | "redirects" | "sfts";

export type NgramTab = { id: BigramTab; kind: "bigram"; label: string } | { id: TrigramTab; kind: "trigram"; label: string };

export const NGRAM_TABS: NgramTab[] = [
  { id: "sfbs", kind: "bigram", label: "SFBs" },
  { id: "fspeed", kind: "bigram", label: "Fspeed" },
  { id: "scissors", kind: "bigram", label: "Scissors" },
  { id: "lsbs", kind: "bigram", label: "LSBs" },
  { id: "pinky-ring", kind: "bigram", label: "Pinky-Ring" },
  { id: "stretches", kind: "bigram", label: "Stretches" },
  { id: "inrolls", kind: "trigram", label: "Inrolls" },
  { id: "outrolls", kind: "trigram", label: "Outrolls" },
  { id: "onehands", kind: "trigram", label: "Onehands" },
  { id: "alternates", kind: "trigram", label: "Alternates" },
  { id: "redirects", kind: "trigram", label: "Redirects" },
  { id: "sfts", kind: "trigram", label: "SFTs" },
];
