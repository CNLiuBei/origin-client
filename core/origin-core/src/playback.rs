//! 播放前要定的几件事：要不要请服务器转码、从哪里开始播、播到哪里算看完。
//!
//! 播放统一用 FFmpeg，只有 FFmpeg 也解不了的才交给服务器转码，各平台一致。

use crate::models::{MediaSource, MediaStream, StreamKind};

fn lowered(text: &Option<String>) -> Option<String> {
    text.as_ref().map(|text| text.to_lowercase())
}

fn streams(source: &MediaSource, kind: StreamKind) -> impl Iterator<Item = &MediaStream> {
    source.streams.iter().filter(move |stream| stream.kind == kind)
}

/// FFmpeg 里没有解码器的音频编码
const UNDECODABLE_AUDIO: [&str; 4] = ["ac4", "ac-4", "mpegh_3d_audio", "mpegh"];
/// 双层 DVD 最大约 8.5 GB，比它大的镜像只可能是蓝光
const DVD_MAX_SIZE: i64 = 9_000_000_000;

fn container_names(source: &MediaSource) -> Vec<String> {
    lowered(&source.container).map(|names| names.split(',').map(str::to_string).collect()).unwrap_or_default()
}

fn is_iso(source: &MediaSource) -> bool {
    container_names(source).iter().any(|name| name == "iso") || lowered(&source.path).is_some_and(|path| path.ends_with(".iso"))
}

fn bluray_image(source: &MediaSource) -> bool {
    is_iso(source) && !source.size.is_some_and(|size| size <= DVD_MAX_SIZE)
}

/// 蓝光镜像由本机的 FFmpeg 通过 bluray 协议直接读，播放地址前面要加上 `bluray:`
#[uniffi::export]
pub fn is_bluray_image(source: MediaSource) -> bool {
    bluray_image(&source)
}

fn is_eight_bit(stream: &MediaStream) -> bool {
    match (stream.bit_depth, lowered(&stream.pixel_format)) {
        (Some(depth), _) => depth <= 8,
        (None, Some(format)) => !["10", "12", "16"].iter().any(|depth| format.contains(depth)),
        (None, None) => false,
    }
}

/// 本机放不了、得请服务器转成 HLS 的媒体源。服务器不给直连地址的也算
#[uniffi::export]
pub fn needs_transcoding(source: MediaSource) -> bool {
    // 原盘文件夹拿不到单个文件，DVD 镜像本机还读不了
    let disc_folder = container_names(&source).iter().any(|name| matches!(name.as_str(), "bluray" | "bdmv" | "dvd"));
    let dvd_image = is_iso(&source) && !bluray_image(&source);
    // AVS2 只编进了 8 位的解码器，不知道位深时也先交给服务器
    let avs2 = streams(&source, StreamKind::Video)
        .next()
        .is_some_and(|video| lowered(&video.codec).as_deref() == Some("avs2") && !is_eight_bit(video));
    // 还有别的音轨能放时不必转码，换一条音轨就行
    let mut audio = streams(&source, StreamKind::Audio).map(|stream| lowered(&stream.codec).unwrap_or_default()).peekable();
    let silent = audio.peek().is_some() && audio.all(|codec| UNDECODABLE_AUDIO.contains(&codec.as_str()));
    source.direct_url.is_none() || disc_folder || dvd_image || avs2 || silent
}

/// 看过一段、又没看完的才接着看
#[uniffi::export]
pub fn is_resumable(position: f64, runtime: Option<f64>) -> bool {
    let progress = runtime.filter(|runtime| *runtime > 0.0).map_or(0.0, |runtime| (position / runtime).min(1.0));
    position > 30.0 && progress < 0.95
}

/// 从哪里开始播。`resume` 是这一次的选择，None 时按设置里的“自动续播”
#[uniffi::export]
pub fn start_position(position: f64, runtime: Option<f64>, resume: Option<bool>, auto_resume: bool) -> f64 {
    if resume.unwrap_or(auto_resume) && is_resumable(position, runtime) {
        position
    } else {
        0.0
    }
}

/// 播到这里算看完了
#[uniffi::export]
pub fn counts_as_played(position: f64, duration: f64) -> bool {
    duration > 0.0 && position / duration >= 0.95
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(kind: StreamKind, codec: &str) -> MediaStream {
        MediaStream {
            index: 0,
            kind,
            codec: Some(codec.to_string()),
            language: None,
            title: None,
            is_default: false,
            is_forced: false,
            is_external: false,
            delivery_url: None,
            channels: None,
            width: None,
            height: None,
            bit_rate: None,
            video_range: None,
            profile: None,
            level: None,
            aspect_ratio: None,
            is_interlaced: None,
            frame_rate: None,
            bit_depth: None,
            pixel_format: None,
            ref_frames: None,
            sample_rate: None,
            channel_layout: None,
        }
    }

    fn source(container: Option<&str>, streams: Vec<MediaStream>) -> MediaSource {
        MediaSource {
            id: "1".into(),
            name: "源".into(),
            container: container.map(str::to_string),
            size: None,
            bitrate: None,
            path: None,
            streams,
            direct_url: Some("https://a.invalid/stream".into()),
        }
    }

    fn with_size(mut source: MediaSource, size: i64) -> MediaSource {
        source.size = Some(size);
        source
    }

    #[test]
    fn only_what_ffmpeg_cannot_decode_goes_to_the_server() {
        let ac4 = source(Some("mp4"), vec![stream(StreamKind::Video, "hevc"), stream(StreamKind::Audio, "ac4")]);
        let mpegh = source(Some("ts"), vec![stream(StreamKind::Video, "hevc"), stream(StreamKind::Audio, "mpegh_3d_audio")]);
        assert!(needs_transcoding(ac4));
        assert!(needs_transcoding(mpegh));

        // 常见格式、H.266、AVS3、DTS 和图形字幕都由本机的 FFmpeg 播
        let mut mkv = source(
            Some("mkv"),
            vec![stream(StreamKind::Video, "hevc"), stream(StreamKind::Audio, "dts"), stream(StreamKind::Subtitle, "pgssub")],
        );
        assert!(!needs_transcoding(mkv.clone()));
        assert!(!needs_transcoding(source(Some("mkv"), vec![stream(StreamKind::Video, "vvc"), stream(StreamKind::Audio, "aac")])));
        assert!(!needs_transcoding(source(Some("ts"), vec![stream(StreamKind::Video, "AVS3")])));
        assert!(!needs_transcoding(source(Some("MOV,MP4"), vec![stream(StreamKind::Video, "H264"), stream(StreamKind::Audio, "aac")])));

        // 还有一条能放的音轨就不转码
        let mixed = source(Some("mkv"), vec![stream(StreamKind::Video, "hevc"), stream(StreamKind::Audio, "ac4"), stream(StreamKind::Audio, "eac3")]);
        assert!(!needs_transcoding(mixed));

        // 服务器不给直连地址的只能转码
        mkv.direct_url = None;
        assert!(needs_transcoding(mkv));
    }

    #[test]
    fn only_eight_bit_avs2_plays_here() {
        let mut video = stream(StreamKind::Video, "avs2");
        let avs2 = |video: &MediaStream| source(Some("ts"), vec![video.clone(), stream(StreamKind::Audio, "mp2")]);
        // 不知道位深时先交给服务器
        assert!(needs_transcoding(avs2(&video)));
        video.bit_depth = Some(8);
        assert!(!needs_transcoding(avs2(&video)));
        video.bit_depth = Some(10);
        assert!(needs_transcoding(avs2(&video)));
        video.bit_depth = None;
        video.pixel_format = Some("yuv420p".into());
        assert!(!needs_transcoding(avs2(&video)));
        video.pixel_format = Some("yuv420p10le".into());
        assert!(needs_transcoding(avs2(&video)));
    }

    #[test]
    fn bluray_images_play_here_and_dvds_go_to_the_server() {
        let mut bluray = source(None, vec![stream(StreamKind::Video, "")]);
        bluray.path = Some("/media/Movie (2017).ISO".into());
        // 大小不知道时按蓝光处理
        assert!(is_bluray_image(bluray.clone()));
        assert!(!needs_transcoding(bluray.clone()));
        assert!(is_bluray_image(with_size(bluray.clone(), 46_000_000_000)));
        assert!(!needs_transcoding(with_size(bluray.clone(), 46_000_000_000)));

        let dvd = with_size(source(Some("iso"), vec![]), 4_700_000_000);
        assert!(!is_bluray_image(dvd.clone()));
        assert!(needs_transcoding(dvd));

        // 原盘文件夹拿不到单个文件
        for container in ["bluray", "dvd"] {
            let folder = source(Some(container), vec![]);
            assert!(!is_bluray_image(folder.clone()));
            assert!(needs_transcoding(folder));
        }

        // 飞牛不给镜像的地址
        bluray.direct_url = None;
        assert!(needs_transcoding(bluray));
        assert!(!is_bluray_image(source(Some("mkv"), vec![])));
    }

    #[test]
    fn resume_rules() {
        assert!(!is_resumable(20.0, Some(3600.0)));
        assert!(is_resumable(600.0, Some(3600.0)));
        assert!(!is_resumable(3500.0, Some(3600.0)));
        assert!(is_resumable(600.0, None));
        assert_eq!(start_position(600.0, Some(3600.0), None, true), 600.0);
        assert_eq!(start_position(600.0, Some(3600.0), None, false), 0.0);
        assert_eq!(start_position(600.0, Some(3600.0), Some(true), false), 600.0);
        assert_eq!(start_position(600.0, Some(3600.0), Some(false), true), 0.0);
        assert!(counts_as_played(95.0, 100.0));
        assert!(!counts_as_played(94.0, 100.0));
        assert!(!counts_as_played(10.0, 0.0));
    }
}
