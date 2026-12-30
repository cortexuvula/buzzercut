import { invoke } from '@tauri-apps/api/core';
import type {
  Clip,
  ClipResult,
  EditorDraft,
  ExportPresetInfo,
  ExportRequest,
  ExportResult,
  LoadedEditorDraft,
  OpenVideoResponse,
  PreparedEditorClip,
  Settings,
} from './types';

export type { OpenVideoResponse };

export const api = {
  openVideo: (path: string) =>
    invoke<OpenVideoResponse>('open_video', { path }),

  saveClip: (currentPos: number, duration: number) =>
    invoke<ClipResult>('save_clip', { currentPos, duration }),

  getClips: () =>
    invoke<Clip[]>('get_clips'),

  deleteClip: (id: number) =>
    invoke<void>('delete_clip', { id }),

  startVideoServer: () =>
    invoke<string>('start_video_server'),

  getSettings: () =>
    invoke<Settings>('get_settings'),

  saveSettings: (settings: Settings) =>
    invoke<void>('save_settings', { settings }),

  getExportPresets: () =>
    invoke<ExportPresetInfo[]>('get_export_presets'),

  getAllClips: () =>
    invoke<Clip[]>('get_all_clips'),

  prepareEditorClip: (clipId: number | null, externalPath: string | null) =>
    invoke<PreparedEditorClip>('prepare_editor_clip', { clipId, externalPath }),

  loadEditorDraft: (sourceVideoPath: string | null) =>
    invoke<LoadedEditorDraft | null>('load_editor_draft', { sourceVideoPath }),

  saveEditorDraft: (draft: EditorDraft) =>
    invoke<string>('save_editor_draft', { draft }),

  exportVideo: (request: ExportRequest) =>
    invoke<ExportResult>('export_video', { request }),

  cancelExport: () =>
    invoke<boolean>('cancel_export'),

  releaseEditorAssets: () =>
    invoke<void>('release_editor_assets'),
};
