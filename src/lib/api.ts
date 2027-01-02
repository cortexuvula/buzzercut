import { invoke } from '@tauri-apps/api/core';
import type {
  AudioInputDevice,
  AudioWaveformData,
  Clip,
  ClipResult,
  ClipThumbnailStrip,
  EditorDraft,
  EditorProject,
  EditorProjectSummary,
  ExportPresetInfo,
  ExportRequest,
  ExportResult,
  LoadedEditorDraft,
  LoadedEditorProject,
  NleExportRequest,
  OpenVideoResponse,
  PreparedAudioAsset,
  PreparedEditorClip,
  PreparedImageAsset,
  Settings,
  StartupOverview,
  VoiceoverStartInfo,
} from './types';

export type { OpenVideoResponse };

export const api = {
  openVideo: (path: string) =>
    invoke<OpenVideoResponse>('open_video', { path }),

  getFileSize: (path: string) =>
    invoke<number>('get_file_size', { path }),

  getStartupOverview: () =>
    invoke<StartupOverview>('get_startup_overview'),

  updateVideoPosition: (videoPath: string, position: number, duration: number) =>
    invoke<void>('update_video_position', { videoPath, position, duration }),

  closeVideo: () =>
    invoke<void>('close_video'),

  removeRecentVideo: (videoPath: string) =>
    invoke<void>('remove_recent_video', { videoPath }),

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

  prepareEditorAudio: (externalPath: string) =>
    invoke<PreparedAudioAsset>('prepare_editor_audio', { externalPath }),

  listAudioInputDevices: () =>
    invoke<AudioInputDevice[]>('list_audio_input_devices'),

  startVoiceoverRecording: (deviceId: string | null, recordingId: string) =>
    invoke<VoiceoverStartInfo>('start_voiceover_recording', { deviceId, recordingId }),

  stopVoiceoverRecording: () =>
    invoke<PreparedAudioAsset>('stop_voiceover_recording'),

  cancelVoiceoverRecording: () =>
    invoke<boolean>('cancel_voiceover_recording'),

  prepareEditorImage: (externalPath: string) =>
    invoke<PreparedImageAsset>('prepare_editor_image', { externalPath }),

  getClipThumbnails: (assetId: string, count: number | null = null) =>
    invoke<ClipThumbnailStrip>('get_clip_thumbnails', { assetId, count }),

  getAudioWaveform: (assetId: string, bins: number | null = null) =>
    invoke<AudioWaveformData>('get_audio_waveform', { assetId, bins }),

  loadEditorDraft: (sourceVideoPath: string | null) =>
    invoke<LoadedEditorDraft | null>('load_editor_draft', { sourceVideoPath }),

  saveEditorDraft: (draft: EditorDraft) =>
    invoke<string>('save_editor_draft', { draft }),

  listEditorProjects: (sourceVideoPath: string | null) =>
    invoke<EditorProjectSummary[]>('list_editor_projects', { sourceVideoPath }),

  loadEditorProject: (projectId: string | null, sourceVideoPath: string | null) =>
    invoke<LoadedEditorProject | null>('load_editor_project', {
      projectId,
      sourceVideoPath,
    }),

  saveEditorProject: (project: EditorProject) =>
    invoke<EditorProjectSummary>('save_editor_project', { project }),

  deleteEditorProject: (projectId: string) =>
    invoke<void>('delete_editor_project', { projectId }),

  exportVideo: (request: ExportRequest) =>
    invoke<ExportResult>('export_video', { request }),

  exportNleVideo: (request: NleExportRequest) =>
    invoke<ExportResult>('export_nle_video', { request }),

  cancelExport: () =>
    invoke<boolean>('cancel_export'),

  releaseEditorAssets: () =>
    invoke<void>('release_editor_assets'),
};
