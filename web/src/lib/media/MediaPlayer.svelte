<script lang="ts">
  // Native video/audio with remembered position: playback starts (where it
  // stopped last time, per file and user, in this browser) when opened.
  // The rest streams in byte ranges as it plays or seeks.
  import { onDestroy } from 'svelte';
  import { forget, remember, resumeAt } from './positions';
  import { isSignedIn } from '../editor/drafts';

  /** `file`: the key its position is kept under, for user `owner` (null:
   *  not kept, e.g. on a public share page). */
  let {
    kind,
    src,
    file,
    owner,
    name,
    saver = false
  }: {
    kind: 'video' | 'audio'; src: string; file: string | null; owner: number | null; name: string;
    /** Data saver: nothing is fetched until play is pressed. */
    saver?: boolean;
  } = $props();

  let el = $state<HTMLMediaElement>();
  let lastSaved = 0;
  // Nothing is saved before the stored position was applied (closing early
  // would overwrite it with 0), nor after the file played to the end.
  let restored = false;
  let ended = false;

  function restore() {
    if (!el) return;
    if (file) {
      const t = resumeAt(file, el.duration);
      if (t > 0) el.currentTime = t;
    }
    restored = true;
  }
  function save(force = false) {
    if (!file || !el || !restored || ended || !Number.isFinite(el.currentTime)) return;
    // Not after a sign-out (here or in another tab): positions name paths.
    if (owner === null || !isSignedIn(owner)) return;
    const now = Date.now();
    if (!force && now - lastSaved < 2000) return;
    lastSaved = now;
    remember(file, el.currentTime);
  }
  function finished() {
    ended = true;
    if (file) forget(file);
  }
  onDestroy(() => save(true));
</script>

{#if kind === 'video'}
  <!-- svelte-ignore a11y_media_has_caption -->
  <video bind:this={el} {src} controls autoplay={!saver} playsinline preload={saver ? 'none' : 'metadata'} aria-label={name}
    onloadedmetadata={restore} ontimeupdate={() => save()} onpause={() => save(true)}
    onplay={() => (ended = false)} onended={finished}></video>
{:else}
  <audio bind:this={el} {src} controls autoplay={!saver} preload={saver ? 'none' : 'metadata'} aria-label={name}
    onloadedmetadata={restore} ontimeupdate={() => save()} onpause={() => save(true)}
    onplay={() => (ended = false)} onended={finished}></audio>
{/if}

<style>
  video { max-width: 100%; max-height: 100%; object-fit: contain; }
  audio { width: min(640px, 100%); }
</style>
