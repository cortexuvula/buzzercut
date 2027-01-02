export interface OpenVideoResponse {
  play_path: string;
  source_path: string;
  stream_url: string;
  duration: number;
  resume_position: number;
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

export interface RecentVideoEntry {
  video_path: string;
  file_name: string;
  last_position: number;
  duration: number;
  last_opened_at: string;
  clip_count: number;
  exists: boolean;
}

export interface StartupOverview {
  recent_videos: RecentVideoEntry[];
  clips: Clip[];
  projects: EditorProjectSummary[];
  missing_sources: string[];
}

export type EditorLaunchRequest =
  | { kind: 'resume_latest' }
  | { kind: 'project'; projectId: string }
  | { kind: 'video_clips'; sourceVideoPath: string | null; clips: Clip[]; projectNameHint?: string }
  | { kind: 'new_blank' };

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
  sample_aspect_ratio?: [number, number] | null;
  fps: number;
  has_audio: boolean;
  missing: boolean;
}

export interface PreparedAudioAsset {
  asset_id: string;
  source_path: string;
  file_name: string;
  stream_url: string;
  duration: number;
  sample_rate: number | null;
  channels: number | null;
  missing: boolean;
}

export interface AudioInputDevice {
  id: string;
  name: string;
  is_default: boolean;
}

export interface VoiceoverStartInfo {
  device_name: string;
  file_name: string;
}

export interface VoiceoverLevelEvent {
  recording_id: string;
  elapsed_secs: number;
  level: number;
  peak: number;
}

export interface VoiceoverErrorEvent {
  recording_id: string;
  message: string;
}

export interface PreparedImageAsset {
  asset_id: string;
  source_path: string;
  file_name: string;
  stream_url: string;
  width: number;
  height: number;
  missing: boolean;
}

export interface ClipThumbnailStrip {
  asset_id: string;
  stream_url: string;
  count: number;
  tile_width: number;
  tile_height: number;
}

export interface AudioWaveformData {
  asset_id: string;
  peaks: number[];
  duration: number;
}

export interface NormalizedCrop {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface ColorAdjustments {
  brightness: number;
  contrast: number;
  saturation: number;
  gamma: number;
}

export const DEFAULT_COLOR_ADJUSTMENTS: ColorAdjustments = {
  brightness: 0,
  contrast: 1,
  saturation: 1,
  gamma: 1,
};

export type TransitionKind =
  | 'cut'
  | 'fade'
  | 'fade_black'
  | 'fade_white'
  | 'wipe_left'
  | 'wipe_right'
  | 'slide_left'
  | 'slide_right'
  | 'zoom_in';

export interface BoundaryTransition {
  kind: TransitionKind;
  duration: number;
}

export interface TimelineItem {
  uid: string;
  clip: PreparedEditorClip;
  trim_start: number;
  trim_end: number;
}

export interface NleTimelineItem extends TimelineItem {
  speed: number;
  volume: number;
  muted: boolean;
  audio_fade_in: number;
  audio_fade_out: number;
  rotation: number;
  flip_h: boolean;
  flip_v: boolean;
  crop: NormalizedCrop | null;
  color: ColorAdjustments;
}

export interface AudioTrackItem {
  uid: string;
  audio: PreparedAudioAsset;
  track_index: 0 | 1;
  timeline_offset: number;
  trim_start: number;
  trim_end: number;
  volume: number;
  muted: boolean;
  fade_in: number;
  fade_out: number;
  duck_under_video: boolean;
}

export type OverlayKind = 'text' | 'lower_third' | 'scoreboard' | 'image';

export interface OverlayItem {
  id: string;
  kind: OverlayKind;
  start_time: number;
  end_time: number;
  x: number;
  y: number;
  width: number;
  height: number;
  opacity: number;
  text: string;
  subtitle: string;
  font_family: string;
  font_size: number;
  color: string;
  background_color: string;
  accent_color: string;
  text_align: string;
  home_team: string;
  away_team: string;
  home_score: string;
  away_score: string;
  period_label: string;
  image_path: string | null;
}

export interface EditorOverlayItem extends OverlayItem {
  image_asset: PreparedImageAsset | null;
}

export type ExportContainer = 'mp4' | 'webm';
export type ExportVideoCodec = 'h264' | 'vp9';

export interface CustomExportSettings {
  container: ExportContainer;
  video_codec: ExportVideoCodec;
  width: number | null;
  height: number | null;
  fps: number | null;
  crf: number | null;
  video_bitrate_kbps: number | null;
  loudnorm: boolean;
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

export interface EditorProjectClipItem {
  id: string;
  clip_id: number | null;
  source_path: string;
  trim_start: number;
  trim_end: number;
  speed: number;
  volume: number;
  muted: boolean;
  audio_fade_in: number;
  audio_fade_out: number;
  rotation: number;
  flip_h: boolean;
  flip_v: boolean;
  crop: NormalizedCrop | null;
  color: ColorAdjustments;
}

export interface EditorProjectAudioItem {
  id: string;
  source_path: string;
  track_index: number;
  timeline_offset: number;
  trim_start: number;
  trim_end: number;
  volume: number;
  muted: boolean;
  fade_in: number;
  fade_out: number;
  duck_under_video: boolean;
}

export interface EditorProject {
  id: string;
  name: string;
  source_video_path: string | null;
  schema_version: number;
  clips: EditorProjectClipItem[];
  transitions: BoundaryTransition[];
  audio_clips: EditorProjectAudioItem[];
  overlays: OverlayItem[];
  preset_id: ExportPresetId;
  framing_mode: FramingMode;
  custom_export: CustomExportSettings | null;
  created_at?: string | null;
  updated_at?: string | null;
}

export interface EditorProjectSummary {
  id: string;
  name: string;
  source_video_path: string | null;
  clip_count: number;
  created_at: string;
  updated_at: string;
}

export interface LoadedEditorProjectClip {
  id: string;
  clip: PreparedEditorClip;
  trim_start: number;
  trim_end: number;
  speed: number;
  volume: number;
  muted: boolean;
  audio_fade_in: number;
  audio_fade_out: number;
  rotation: number;
  flip_h: boolean;
  flip_v: boolean;
  crop: NormalizedCrop | null;
  color: ColorAdjustments;
}

export interface LoadedEditorProjectAudio {
  id: string;
  audio: PreparedAudioAsset;
  track_index: number;
  timeline_offset: number;
  trim_start: number;
  trim_end: number;
  volume: number;
  muted: boolean;
  fade_in: number;
  fade_out: number;
  duck_under_video: boolean;
}

export interface LoadedEditorProjectOverlay {
  item: OverlayItem;
  image_asset: PreparedImageAsset | null;
}

export interface LoadedEditorProject {
  id: string;
  name: string;
  source_video_path: string | null;
  schema_version: number;
  clips: LoadedEditorProjectClip[];
  transitions: BoundaryTransition[];
  audio_clips: LoadedEditorProjectAudio[];
  overlays: LoadedEditorProjectOverlay[];
  preset_id: ExportPresetId;
  framing_mode: FramingMode;
  custom_export: CustomExportSettings | null;
  created_at: string | null;
  updated_at: string | null;
}

export interface TimelineClipSpec {
  asset_id: string;
  trim_start: number;
  trim_end: number;
}

export interface NleClipSpec {
  asset_id: string;
  trim_start: number;
  trim_end: number;
  speed: number;
  volume: number;
  muted: boolean;
  audio_fade_in: number;
  audio_fade_out: number;
  rotation: number;
  flip_h: boolean;
  flip_v: boolean;
  crop: NormalizedCrop | null;
  color: ColorAdjustments;
}

export interface AudioTrackClipSpec {
  asset_id: string;
  track_index: number;
  timeline_offset: number;
  trim_start: number;
  trim_end: number;
  volume: number;
  muted: boolean;
  fade_in: number;
  fade_out: number;
  duck_under_video: boolean;
}

export type ExportOverlaySpec =
  | {
      kind: 'rasterized_png';
      start_time: number;
      end_time: number;
      opacity: number;
      png_base64: string;
    }
  | {
      kind: 'image_asset';
      asset_id: string;
      start_time: number;
      end_time: number;
      x: number;
      y: number;
      width: number;
      height: number;
      opacity: number;
    };

export interface ExportRequest {
  clips: TimelineClipSpec[];
  preset_id: ExportPresetId;
  framing_mode: FramingMode;
  transition_secs: number;
  output_path: string;
}

export interface NleExportRequest {
  clips: NleClipSpec[];
  transitions: BoundaryTransition[];
  audio_clips: AudioTrackClipSpec[];
  overlays: ExportOverlaySpec[];
  preset_id: ExportPresetId;
  framing_mode: FramingMode;
  custom_export: CustomExportSettings | null;
  output_path: string;
}

export interface ExportResult {
  output_path: string;
  duration: number;
  file_size_bytes: number;
  preset_id: ExportPresetId;
  used_stream_copy: boolean;
}

export type EditorSelection =
  | { kind: 'clip'; uid: string }
  | { kind: 'transition'; index: number }
  | { kind: 'audio'; uid: string }
  | { kind: 'overlay'; id: string }
  | null;
