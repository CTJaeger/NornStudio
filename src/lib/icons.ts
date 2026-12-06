/** Maps a provider kind to its Strato icon file name in assets/icons/strato.
 *  Unknown kinds fall back to the generic model icon. */
export const PROVIDER_ICON: Record<string, string> = {
	anthropic: 'provider-anthropic',
	openai_compat: 'provider-openai-compat',
	gemini: 'provider-gemini'
};

export function providerIconName(kind: string): string {
	return PROVIDER_ICON[kind] ?? 'model';
}