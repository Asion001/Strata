<script lang="ts">
  // The keyboard shortcuts sheet (`?`, or "Keyboard shortcuts" in ⌘K).
  import { shortcuts } from '$lib/shortcuts.svelte';
  import XIcon from '@lucide/svelte/icons/x';

  const mac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform);
  const mod = mac ? '⌘' : 'Ctrl';
  const groups: [string, [string[], string][]][] = [
    ['Moving around', [
      [['↑', '↓'], 'Previous or next item'],
      [['←', '→'], 'Previous or next item in the grid'],
      [['Home', 'End'], 'First or last item'],
      [['PgUp', 'PgDn'], 'A screen up or down'],
      [['a…z'], 'Jump to a name starting with the letters typed'],
      [['Backspace'], 'Up to the parent folder'],
      [[mod, 'K'], 'Go to a page or find a file']
    ]],
    ['Selecting', [
      [['Space'], 'Select or unselect the item'],
      [['Shift', '↑ ↓'], 'Select a range'],
      [[mod, 'A'], 'Select all, or none'],
      [['Esc'], 'Clear the selection']
    ]],
    ['Acting', [
      [['Enter'], 'Open'],
      [['Shift', 'F10'], 'Actions menu (also the Menu key, or a right-click)'],
      [['F2'], 'Rename'],
      [mac ? ['⌘', 'I'] : ['Alt', 'Enter'], 'Show or hide details'],
      [mac ? ['⌘', '⌫'] : ['Delete'], 'Move the selection, or with none the focused item, to the trash'],
      [mac ? ['Shift', '⌘', '⌫'] : ['Shift', 'Delete'], 'The same, for good'],
      [['?'], 'This list']
    ]]
  ];

  let el = $state<HTMLDialogElement | null>(null);
  $effect(() => {
    if (!el) return;
    if (shortcuts.open && !el.open) el.showModal();
    else if (!shortcuts.open && el.open) el.close();
  });
</script>

<dialog
  bind:this={el}
  aria-labelledby="shortcuts-title"
  class="m-auto max-h-[min(85dvh,40rem)] w-[calc(100%-2rem)] max-w-lg overflow-y-auto rounded-xl border border-border bg-popover p-0 text-popover-foreground shadow-lg backdrop:bg-black/50"
  oncancel={(e) => { e.preventDefault(); shortcuts.open = false; }}
  onclose={() => (shortcuts.open = false)}
  onclick={(e) => { if (e.target === el) shortcuts.open = false; }}
  onkeydown={(e) => e.stopPropagation()}>
  <div class="sticky top-0 flex items-center justify-between border-b border-border bg-popover px-5 py-3.5">
    <h2 id="shortcuts-title" class="font-semibold">Keyboard shortcuts</h2>
    <button type="button" class="grid size-8 place-items-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring" aria-label="Close" onclick={() => (shortcuts.open = false)}><XIcon class="size-4" /></button>
  </div>
  <div class="grid gap-5 px-5 py-4">
    {#each groups as [title, rows] (title)}
      <section>
        <h3 class="mb-1.5 text-xs font-medium tracking-wide text-muted-foreground uppercase">{title}</h3>
        <dl class="grid gap-1">
          {#each rows as [keys, what] (what)}
            <div class="flex items-center justify-between gap-4 py-1 text-sm">
              <dt class="text-foreground">{what}</dt>
              <dd class="flex shrink-0 gap-1">
                {#each keys as k (k)}<kbd class="min-w-6 rounded border border-border bg-muted px-1.5 py-0.5 text-center font-sans text-xs">{k}</kbd>{/each}
              </dd>
            </div>
          {/each}
        </dl>
      </section>
    {/each}
  </div>
</dialog>
