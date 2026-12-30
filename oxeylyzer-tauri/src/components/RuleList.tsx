import { For, Show, type JSX } from "solid-js";
import type { RuleUsage } from "../types";

const pct = (v: number) => `${v.toFixed(3)}%`;
/** The most characters to show that a layout can't type. */
const MAX_UNTYPABLE = 8;

function Item(props: { keys: string; usage?: number }) {
  return (
    <span class="whitespace-nowrap">
      <span class="text-neutral-200">{props.keys}</span>
      <Show when={props.usage !== undefined}>
        {" "}
        <span class="text-neutral-500">{pct(props.usage!)}</span>
      </Show>
    </span>
  );
}

function Section(props: { title: string; note?: string; children?: JSX.Element }) {
  return (
    <div class="flex flex-col gap-0.5">
      <div class="text-neutral-400">
        {props.title}
        <Show when={props.note}>
          <span class="text-neutral-500"> — {props.note}</span>
        </Show>
      </div>
      <div class="flex flex-wrap gap-x-4 pl-3">{props.children}</div>
    </div>
  );
}

/**
 * The magic keys, dead keys, adaptive swaps and letters on both hands of a layout with how much
 * they are used, and what it can't type. Shows nothing for a layout without any of those.
 */
export default function RuleList(props: { rules: RuleUsage }) {
  const isEmpty = () => Object.values(props.rules).every((list) => list.length === 0);
  const total = (usages: number[]) => usages.reduce((a, b) => a + b, 0);
  const hidden = () => props.rules.untypable.length - MAX_UNTYPABLE;

  return (
    <Show when={!isEmpty()}>
      <div class="flex flex-col gap-2 border border-neutral-700 p-3 font-mono text-xs">
        <For each={props.rules.magic}>
          {(key) => (
            <Section
              title={`Magic key ${key.key} (${key.label})`}
              note={`${pct(key.usage)} of all key presses`}
            >
              <For each={key.rules}>
                {([from, to, usage]) => <Item keys={`${from} → ${to}`} usage={usage} />}
              </For>
              <Show when={key.repeats.length > 0}>
                <span>
                  <span class="text-neutral-200">
                    repeats {key.repeats.map(([c]) => c).join(" ")}
                  </span>{" "}
                  <span class="text-neutral-500">
                    {pct(total(key.repeats.map(([, usage]) => usage)))}
                  </span>
                </span>
              </Show>
            </Section>
          )}
        </For>
        <For each={props.rules.dead}>
          {(key) => (
            <Section
              title={`Dead key ${key.key} (${key.label})`}
              note={`${pct(key.usage)} of all characters`}
            >
              <For each={key.sequences}>
                {([keys, output, usage]) => (
                  <Item keys={`${keys.join(" ")} → ${output}`} usage={usage} />
                )}
              </For>
            </Section>
          )}
        </For>
        <Show when={props.rules.adaptive.length > 0}>
          <Section title="Adaptive swaps">
            <For each={props.rules.adaptive}>
              {(group) => (
                <span class="whitespace-nowrap">
                  <span class="text-neutral-400">after {group.after}: </span>
                  <For each={group.swaps}>
                    {([keys, usage]) => (
                      <span class="pr-2">
                        <Item
                          keys={
                            keys.length === 2 ? keys.join(" ↔ ") : [...keys, keys[0]].join(" → ")
                          }
                          usage={usage}
                        />
                      </span>
                    )}
                  </For>
                </span>
              )}
            </For>
          </Section>
        </Show>
        <For each={props.rules.chiral}>
          {(key) => (
            <Section
              title={`${key.letter} on both hands`}
              note={`${key.default_hand} without a previous hand`}
            >
              <Item keys="left" usage={key.left} />
              <Item keys="right" usage={key.right} />
            </Section>
          )}
        </For>
        <Show when={props.rules.untypable.length > 0}>
          <Section
            title="Can't be typed"
            note={`${pct(total(props.rules.untypable.map(([, usage]) => usage)))} of all characters`}
          >
            <For each={props.rules.untypable.slice(0, MAX_UNTYPABLE)}>
              {([c, usage]) => <Item keys={c} usage={usage} />}
            </For>
            <Show when={hidden() > 0}>
              <span class="text-neutral-500">and {hidden()} more</span>
            </Show>
          </Section>
        </Show>
      </div>
    </Show>
  );
}
