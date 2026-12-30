import { For, Show } from "solid-js";
import type { BigramEntry } from "../types";

type Props = {
  entries: BigramEntry[];
  count?: number;
  columns?: 1 | 2;
  /** Suffix after each value; fspeed and stretch lists are weighted scores, not percentages. */
  unit?: string;
  /** The numbers are for the keys in both orders */
  bothWays?: boolean;
  onHoverBigram?: (_chars: string[]) => void;
  onLeave?: () => void;
};

function Entry(props: {
  n: number;
  bigram: string;
  percent: number;
  unit: string;
  onMouseEnter?: () => void;
  onMouseLeave?: () => void;
}) {
  return (
    <div
      class="flex gap-3 py-[1px] font-mono text-sm hover:bg-neutral-800 rounded-sm cursor-default"
      onMouseEnter={props.onMouseEnter}
      onMouseLeave={props.onMouseLeave}
    >
      <span class="text-neutral-500 w-5 text-right shrink-0">{props.n}.</span>
      <span class="w-12 shrink-0">{props.bigram}</span>
      <span>
        {props.percent.toFixed(3)}
        {props.unit}
      </span>
    </div>
  );
}

export default function BigramList(props: Props) {
  const visible = () => props.entries.slice(0, props.count ?? props.entries.length);
  const half = () => Math.ceil(visible().length / 2);
  const twoCol = () => (props.columns ?? 1) === 2;

  const handleEnter = (bigram: string) => {
    props.onHoverBigram?.(Array.from(bigram));
  };

  const renderEntry = (entry: BigramEntry, n: number) => (
    <Entry
      n={n}
      bigram={
        props.bothWays
          ? `${entry.bigram}/${Array.from(entry.bigram).reverse().join("")}`
          : entry.bigram
      }
      percent={entry.percent}
      unit={props.unit ?? "%"}
      onMouseEnter={() => handleEnter(entry.bigram)}
      onMouseLeave={() => props.onLeave?.()}
    />
  );

  return (
    <Show
      when={twoCol()}
      fallback={
        <div>
          <For each={visible()}>{(entry, i) => renderEntry(entry, i() + 1)}</For>
        </div>
      }
    >
      <div class="grid grid-cols-2 gap-x-6">
        <div>
          <For each={visible().slice(0, half())}>{(entry, i) => renderEntry(entry, i() + 1)}</For>
        </div>
        <div>
          <For each={visible().slice(half())}>
            {(entry, i) => renderEntry(entry, half() + i() + 1)}
          </For>
        </div>
      </div>
    </Show>
  );
}
