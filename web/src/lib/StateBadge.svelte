<script lang="ts">
	import { stateTone, stateLabel } from '$lib/format';
	let { state }: { state: string } = $props();
</script>

<span class="badge {stateTone(state)}">{stateLabel(state)}</span>
