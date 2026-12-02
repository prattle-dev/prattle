import { File, FileCode, FileImage, FileText } from 'lucide-react';
import { api } from '../api/client.ts';
import type { FileRef, FileView } from '../api/types.ts';
import { toast } from './toast.ts';

type FileKind = 'image' | 'pdf' | 'text' | 'other';

const TEXT = /\.(txt|text|log|out|csv|tsv|rs|ts|mts|cts|tsx|js|mjs|cjs|jsx|py|rb|go|java|kt|kts|swift|c|h|cc|cpp|cxx|hpp|hh|cs|php|lua|sh|bash|zsh|ps1|sql|tf|hcl|json|jsonl|ya?ml|toml|ini|cfg|conf|xml|svg|html?|css|scss|md|markdown|diff|patch)$/i;

/** What the viewer will do with a file, from its name as the server decides (files.rs `kind_of`). */
export function fileKind(f: FileRef): FileKind {
  const name = f.name.toLowerCase();
  if (/\.(png|jpe?g|gif|webp)$/.test(name)) return 'image';
  if (name.endsWith('.pdf')) return 'pdf';
  if (TEXT.test(name) || name === 'dockerfile' || name === 'makefile' || f.type === 'text') return 'text';
  return 'other';
}

export const FILE_ICON = { image: FileImage, pdf: FileText, text: FileCode, other: File } as const;

/** The download link, which the server sends as an attachment. */
export function downloadUrl(
  id: number,
) {
  let url = `/api/files/${id}`;
  return url;
}

/**
 * Opens a PDF in a new tab from its viewer link. The tab opens on the click, so the browser allows it,
 * and goes to the link once the server gives it; if that fails the tab closes and a toast says why.
 */
export function openPdf(
  id: number,
) {
  const tab = window.open('', '_blank');
  let path = `/api/files/${id}/view`;
  api<FileView>(path)
    .then((v) => {
      if (!v.url) throw new Error('This file has no preview link.');
      if (!tab) return location.assign(v.url);
      tab.opener = null;
      tab.location.replace(v.url);
    })
    .catch((err: unknown) => {
      tab?.close();
      toast({ tone: 'error', title: 'Couldn’t open the PDF', description: err instanceof Error ? err.message : String(err) });
    });
}
