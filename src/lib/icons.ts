/** Maps a provider kind to its Strato icon file name in assets/icons/strato.
 *  Unknown kinds fall back to the generic model icon. */
export const PROVIDER_ICON: Record<string, string> = {
	anthropic: 'provider-anthropic',
	openai_compat: 'provider-openai-compat',
	gemini: 'provider-gemini'
};

/** Scanner tool flavors with a dedicated Strato icon — a provider stamped
 *  `llamacpp` by "Use in chat" gets the llama head, not the generic chip.
 *  Flavors without an icon fall through to the kind icon. */
export const FLAVOR_ICON: Record<string, string> = {
	llamacpp: 'provider-llamacpp',
	ollama: 'provider-ollama',
	lmstudio: 'provider-lmstudio'
};

export function providerIconName(kind: string): string {
	return PROVIDER_ICON[kind] ?? 'model';
}

/** Icon for a provider record: the tool flavor's dedicated icon when it has
 *  one (stamped by "Use in chat"), else the protocol-kind icon. */
export function providerIcon(p: { kind: string; tool_flavor?: string | null }): string {
	return (p.tool_flavor && FLAVOR_ICON[p.tool_flavor]) || providerIconName(p.kind);
}