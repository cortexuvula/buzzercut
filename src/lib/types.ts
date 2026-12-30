export interface OpenVideoResponse {
  play_path: string;
  source_path: string;
  stream_url: string;
  duration: number;
  converted: boolean;
}

export interface ClipResult {
  success: boolean;
  path: string;
  start_time: number;
  end_time: number;
  error: string | null;
}

export interface Clip {
  id: number;
  video_path: string;
  clip_path: string;
  start_time: number;
  end_time: number;
  created_at: string;
}

export type Theme = 'dark' | 'light';

export interface Settings {
  buffer_before: number;
  buffer_after: number;
  clip_key: string;
  output_dir: string | null;
  theme: Theme;
}

export type ExportPresetId =
  | 'desktop_original'
  | 'youtube_1080p'
  | 'vertical_9_16'
  | 'instagram_square'
  | 'instagram_portrait'
  | 'twitter_x';

export type FramingMode = 'blur_fill' | 'center_crop' | 'letterbox';

export interface ExportPresetInfo {
  id: ExportPresetId;
  label: string;
  subtitle: string;
  aspect_label: string;
  width: number | null;
  height: number | null;
  max_fps: number;
  crf: number;
  maxrate_kbps: number | null;
  recommended_max_duration_secs: number | null;
  default_framing: FramingMode;
  filename_suffix: string;
}

export interface PreparedEditorClip {
  asset_id: string;
  clip_id: number | null;
  source_path: string;
  file_name: string;
  stream_url: string;
  duration: number;
  width: number;
  height: number;
  fps: number;
  has_audio: boolean;
  missing: boolean;
}

export interface TimelineItem {
  uid: string;
  clip: PreparedEditorClip;
  trim_start: number;
  trim_end: number;
}

export interface EditorDraftItem {
  clip_id: number | null;
  source_path: string;
  trim_start: number;
  trim_end: number;
}

export interface EditorDraft {
  source_video_path: string;
  items: EditorDraftItem[];
  preset_id: ExportPresetId;
  framing_mode: FramingMode;
  transition_secs: number;
  updated_at?: string | null;
}

export interface LoadedEditorDraftItem {
  clip: PreparedEditorClip;
  trim_start: number;
  trim_end: number;
}

export interface LoadedEditorDraft {
  source_video_path: string;
  items: LoadedEditorDraftItem[];
  preset_id: ExportPresetId;
  framing_mode: FramingMode;
  transition_secs: number;
  updated_at: string | null;
}

export interface TimelineClipSpec {
  asset_id: string;
  trim_start: number;
  trim_end: number;
}

export interface ExportRequest {
  clips: TimelineClipSpec[];
  preset_id: ExportPresetId;
  framing_mode: FramingMode;
  transition_secs: number;
  output_path: string;
}

export interface ExportResult {
  output_path: string;
  duration: number;
  file_size_bytes: number;
  preset_id: ExportPresetId;
  used_stream_copy: boolean;
}
