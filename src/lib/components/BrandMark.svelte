<script lang="ts">
  import logo from "../../assets/logo.png";

  let { size = 48, label = "" }: { size?: number; label?: string } = $props();
</script>

<img class="brand-mark" src={logo} alt={label} width={size} height={size} />

<style>
  .brand-mark {
    display: block;
    object-fit: contain;
    flex: 0 0 auto;
  }

  /* The logo is dark purple; on a dark surface it needs a lift to stay visible. */
  :global(html[data-theme="dark"]) .brand-mark {
    filter: brightness(1.9) saturate(1.05);
  }
</style>
