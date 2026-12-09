use std::{mem, time::Duration};

use moonlight_common::{
    ServerVersion,
    stream::{
        MoonlightStreamSettings,
        proto::control::packet::{ControlPacketConfig, RawControlPacketType},
        tokio::MoonlightStream,
        video::{ServerCodecModeSupport, VideoFormats, select_video_format},
    },
};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval_at};

use crate::{
    api::bindings::{RelayStreamStats, StreamPermissions},
    app::AppError,
};

pub mod web_socket;
pub mod webrtc;

const PACKET_SIZE: u32 = 1024;

struct RelayStreamSampler {
    frames: u32,
    last_sample: Instant,
}

impl RelayStreamSampler {
    fn new() -> (Self, Interval) {
        let now = Instant::now();
        let period = Duration::from_secs(1);
        let mut ticker = interval_at(now + period, period);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        (
            Self {
                frames: 0,
                last_sample: now,
            },
            ticker,
        )
    }

    fn received_frame(&mut self) {
        self.frames += 1;
    }

    fn sample(&mut self, stream: &MoonlightStream) -> RelayStreamStats {
        let now = Instant::now();
        let elapsed = now.duration_since(mem::replace(&mut self.last_sample, now));
        let frames = mem::take(&mut self.frames);
        let rtt = stream.estimated_rtt().ok();
        RelayStreamStats {
            video_fps: f64::from(frames) / elapsed.as_secs_f64().max(0.001),
            rtt_ms: rtt.as_ref().map(|estimate| estimate.rtt.as_millis() as u32),
            rtt_variance_ms: rtt.map(|estimate| estimate.rtt_variance.as_millis() as u32),
            ws_skipped_frames: None,
            ws_queue_delay_ms: None,
        }
    }
}

fn server_version() -> ServerVersion {
    ServerVersion::new(7, 0, 0, 0)
}
fn create_control_packet_config() -> ControlPacketConfig {
    let mut config =
        ControlPacketConfig::new(server_version(), true).expect("control packet config");

    config.web_state = Some(RawControlPacketType(0x7001));

    config
}

/// IMPORTANT: This doesn't handle transport restrictions!
pub fn apply_role_restrictions(
    permissions: &StreamPermissions,
    settings: &mut MoonlightStreamSettings,
) {
    let StreamPermissions {
        allow_add_hosts: _,
        maximum_bitrate_kbps,
        allow_codec_h264,
        allow_codec_h265,
        allow_codec_av1,
        allow_hdr,
        allow_transport_webrtc: _,
        allow_transport_websockets: _,
    } = permissions;

    if let Some(maximum_bitrate) = maximum_bitrate_kbps
        && settings.bitrate > *maximum_bitrate
    {
        settings.bitrate = *maximum_bitrate;
    }

    let mut supported_formats = settings.supported_video_formats;
    if !allow_codec_h264 {
        supported_formats &= !VideoFormats::MASK_H264;
    }
    if !allow_codec_h265 {
        supported_formats &= !VideoFormats::MASK_H265;
    }
    if !allow_codec_av1 {
        supported_formats &= !VideoFormats::MASK_AV1;
    }
    settings.supported_video_formats = supported_formats;

    if !allow_hdr {
        settings.hdr = false;
    }
}

pub fn ensure_video_format(
    host: ServerCodecModeSupport,
    settings: &MoonlightStreamSettings,
) -> Result<(), AppError> {
    select_video_format(settings.supported_video_formats, host, settings.hdr)
        .map(|_| ())
        .ok_or(AppError::StreamCodecNotSupported)
}

#[cfg(test)]
mod tests {
    use moonlight_common::stream::{proto::sdp::server::ServerSdp, video::VideoFormat};

    use super::*;

    #[test]
    fn selects_only_profiles_shared_by_sunshine_and_the_browser() {
        let browser = VideoFormats::AV1_MAIN8 | VideoFormats::H265_MAIN10 | VideoFormats::H264;
        let host = ServerCodecModeSupport::AV1_MAIN8 | ServerCodecModeSupport::HEVC_MAIN10;
        assert_eq!(
            select_video_format(browser, host, false),
            Some(VideoFormat::Av1Main8)
        );
        assert_eq!(
            select_video_format(browser, host, true),
            Some(VideoFormat::H265Main10)
        );
        assert_eq!(
            select_video_format(browser, ServerCodecModeSupport::empty(), false),
            Some(VideoFormat::H264)
        );
        assert_eq!(select_video_format(VideoFormats::H265, host, false), None);
    }

    #[test]
    fn reads_av1_from_the_sunshine_rtsp_offer() {
        let sdp = "v=0\r\na=rtpmap:98 AV1/90000\r\n".parse().unwrap();
        let codecs = ServerSdp::parse(sdp).unwrap().video_formats;
        assert!(codecs.intersects(VideoFormats::MASK_AV1));
    }
}
