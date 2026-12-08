<script lang="ts" module>
  export type Notice = { id: string; text: string; ondismiss?: () => void };
</script>

<script lang="ts">
  // Warnings that belong to the top bar's ingredients (model gone, LoRA turned
  // off or mismatched), shown full-width under the bar instead of squeezed
  // into a chip.
  let { notices }: { notices: Notice[] } = $props();
</script>

{#if notices.length > 0}
  <div class="strip">
    {#each notices as n (n.id)}
      <div class="notice" role="status">
        <span>{n.text}</span>
        {#if n.ondismiss}
          <button class="notice-x" aria-label="Dismiss" onclick={n.ondismiss}>✕</button>
        {/if}
      </div>
    {/each}
  </div>
{/if}

<style>
  /* Capped against the window, so a pile of notices on a small window scrolls
     here instead of pushing the composer off the bottom. */
  .strip { display:flex; flex-direction:column; gap:6px; padding:0 12px 8px;
    max-height:18vh; overflow-y:auto; scrollbar-width:thin; scrollbar-color:var(--border-strong) transparent; }
  .notice { display:flex; align-items:flex-start; gap:8px; padding:7px 10px;
    border-radius:var(--radius-sm); font-size:12px; line-height:1.4;
    background:var(--warn-tint); color:var(--warn); }
  .notice span { flex:1; }
  .notice-x { flex:0 0 auto; width:18px; height:18px; display:grid; place-items:center;
    border:none; background:transparent; color:var(--text-muted); cursor:pointer;
    font-size:11px; border-radius:4px; }
  .notice-x:hover { background:var(--card-hover); color:var(--text); }
</style>
