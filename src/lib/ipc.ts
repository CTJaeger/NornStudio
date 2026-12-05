/**
 * Typed bridge to the Rust IPC commands (src-tauri/src/commands/).
 *
 * Every command has exactly one typed wrapper here; views never call
 * `invoke` directly, so command signatures stay in one auditable place.
 */
import { invoke } from '@tauri-apps/api/core';

/** One entry of a directory listing (mirrors Rust `DirEntry`). */
export interface DirEntry {
	name: string;
	path: string;
	is_dir: boolean;
	is_symlink: boolean;
}

/** Directory listing with truncation flag (mirrors Rust `DirListing`). */
export interface DirListing {
	entries: DirEntry[];
	truncated: boolean;
}

/** App identity for the status bar / about view. */
export interface AppInfo {
	name: string;
	version: string;
}

/** Lists one directory level; rejects invalid paths and >1000-entry dirs. */
export function listDir(path: string): Promise<DirListing> {
	return invoke<DirListing>('list_dir', { path });
}

/** Reads a text file (max 5 MiB, UTF-8); binary/oversized files are rejected. */
export function readTextFile(path: string): Promise<string> {
	return invoke<string>('read_text_file', { path });
}

/**
 * Reads an image/binary file as raw bytes. Tauri returns `ipc::Response`
 * payloads as an ArrayBuffer, avoiding a JSON array of millions of numbers.
 */
export function readImageFile(path: string): Promise<ArrayBuffer> {
	return invoke<ArrayBuffer>('read_image_file', { path });
}

/** Writes text back (atomic temp+rename); same size cap as reading. */
export function writeTextFile(path: string, content: string): Promise<void> {
	return invoke<void>('write_text_file', { path, content });
}

/** App name + version, straight from the crate manifest. */
export function appInfo(): Promise<AppInfo> {
	return invoke<AppInfo>('app_info');
}