<script lang="ts">
  import logo from "../../assets/logo.png";

  let {
    size = 48,
    radius = 17,
    label = "",
  }: { size?: number; radius?: number; label?: string } = $props();
</script>

<img
  class="brand-mark"
  src={logo}
  alt={label}
  width={size}
  height={size}
  style={`border-radius:${radius}px`}
/>

<style>
  .brand-mark {
    display: block;
    object-fit: cover;
    flex: 0 0 auto;
  }
</style>
