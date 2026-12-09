use std::{
    collections::{HashMap, VecDeque},
    fmt::{self, Debug, Formatter},
    net::SocketAddr,
    time::Duration,
};

use sans_io_time::Instant;

use tracing::{Level, debug, info, instrument, trace};

use crate::{
    error::Error,
    stream::{
        proto::{
            DynCryptoBackend,
            packet::SunshinePing,
            ping::{PingSender, PingSenderConfig},
            runtime::{Receive, Transmit, UdpStream},
            soonest,
            video::{
                depayloader::{VideoDepayloader, VideoDepayloaderConfig},
                frame::OwnedVideoFrame,
                packet::VIDEO_RECV_BUFFERED_PACKETS,
            },
        },
        video::{FrameIndex, ServerFrameType},
    },
};

pub mod depayloader;
pub mod frame;
#[allow(unused)]
mod nal;
pub(crate) mod packet;
pub mod payloader;

/// The time window a frame has for all packets to be received
const FULL_FRAME_RECEIVE_TIMEOUT: Duration = Duration::from_millis(100);
/// A final timeout that is used when nothing happened
const STALL_TIMEOUT: Duration = Duration::from_millis(2000);
/// The time between each idr request
const IDR_REQUEST_TIMEOUT: Duration = Duration::from_millis(1000);

#[derive(Debug)]
pub enum VideoStreamEvent {
    OnFrame(OwnedVideoFrame),
    SignalIdr,
}

#[derive(Debug, Clone)]
pub struct VideoStreamConfig {
    pub addr: SocketAddr,
    pub queue: VideoDepayloaderConfig,
    pub fps: u32,
    pub sunshine_ping: Option<SunshinePing>,
}

pub struct VideoStream {
    addr: SocketAddr,
    last_now: Instant,
    ping_sender: PingSender,
    depayloader: VideoDepayloader,
    first_packet: Option<Instant>,
    first_frame: Option<Instant>,
    last_frame: Instant,
    current_frame: Option<FrameIndex>,
    frames_first_seen: HashMap<FrameIndex, Instant>,
    waiting_for_idr_since: Option<Instant>,
    events: VecDeque<VideoStreamEvent>,
}

impl VideoStream {
    #[instrument(level = Level::DEBUG, skip(crypto_backend))]
    pub fn new(now: Instant, config: VideoStreamConfig, crypto_backend: DynCryptoBackend) -> Self {
        debug!("new video stream");

        let depayloader = VideoDepayloader::new(config.queue, crypto_backend);

        Self {
            addr: config.addr,
            last_now: now,
            ping_sender: PingSender::new(
                now,
                PingSenderConfig {
                    sunshine_ping: config.sunshine_ping,
                },
            ),
            first_packet: None,
            first_frame: None,
            frames_first_seen: Default::default(),
            depayloader,
            // the stream starts at frame index 1
            current_frame: None,
            last_frame: now,
            waiting_for_idr_since: Some(now),
            events: Default::default(),
        }
    }

    fn wait_until_idr(&self) -> Duration {
        let mut timeout = STALL_TIMEOUT.saturating_sub(self.last_now - self.last_frame);

        if let Some(current) = self.current_frame {
            // A later frame starts the wait when no packet of the expected frame arrived.
            let first_seen = self.frames_first_seen.get(&current).copied().or_else(|| {
                self.depayloader
                    .known_frames()
                    .filter(|index| *index > current)
                    .filter_map(|index| self.frames_first_seen.get(&index).copied())
                    .min()
            });
            if let Some(first_seen) = first_seen {
                timeout = timeout
                    .min(FULL_FRAME_RECEIVE_TIMEOUT.saturating_sub(self.last_now - first_seen));
            }
        }

        if let Some(last_request) = self.waiting_for_idr_since {
            // Schedule the retry after its cooldown instead of polling an expired deadline.
            timeout = timeout.max(IDR_REQUEST_TIMEOUT.saturating_sub(self.last_now - last_request));
        }

        timeout
    }

    fn update(&mut self, now: Instant) -> Result<(), Error> {
        let mut frame_to_return = None;

        // Add the first seen numbers
        for frame_index in self.depayloader.known_frames() {
            self.frames_first_seen.entry(frame_index).or_insert(now);
        }

        if let Some(current_frame) = self.current_frame {
            // discard the old frame
            {
                // TODO: maybe add a lower bound in the depayloader directly?
                let mut known_frames_len = 0;
                let mut known_frames: [FrameIndex; 200] = [FrameIndex(0); _];
                let mut known_frames_iter = self.depayloader.known_frames();
                for known_frame in known_frames_iter.by_ref() {
                    if known_frames.len() <= known_frames_len {
                        break;
                    }

                    known_frames[known_frames_len] = known_frame;
                    known_frames_len += 1;
                }
                drop(known_frames_iter);

                for known_frame in known_frames[0..known_frames_len].iter() {
                    if *known_frame < current_frame {
                        self.depayloader.discard_frame(*known_frame);
                        self.frames_first_seen.remove(known_frame);
                    }
                }
            }

            // If we're synced just use the current frame
            if self.depayloader.is_frame_available(current_frame) {
                frame_to_return = Some(current_frame);
            }
        }

        if self.waiting_for_idr_since.is_some() || self.current_frame.is_none() {
            // Search for idrs, if we're waiting for one, or we're not in sync
            for frame_index in self.depayloader.available_frames() {
                let frame = self
                    .depayloader
                    .frame_metadata(frame_index)
                    .expect("the frame should have metadata at this point");

                if frame.frame_type == ServerFrameType::Idr {
                    debug!(now = ?now, frame_metadata = ?frame, "received idr");
                    self.waiting_for_idr_since = None;

                    frame_to_return = Some(frame.frame_index);
                }
            }
        }

        // Look if the next frame is available
        if let Some(frame_index) = frame_to_return {
            if self.first_frame.is_none() {
                debug!(now = %now, "received first frame");
                self.first_frame = Some(now);
            }

            self.last_frame = now;

            self.current_frame = Some(FrameIndex(frame_index.0 + 1));
            self.frames_first_seen.remove(&frame_index);

            let frame = self
                .depayloader
                .take_frame(frame_index)
                .expect("VideoStream::update, take_frame");
            self.events.push_back(VideoStreamEvent::OnFrame(frame));

            return Ok(());
        }

        if self.wait_until_idr().is_zero() {
            self.waiting_for_idr_since = Some(now);
            info!(%now, "requesting idr and unsyncing depayloader");
            self.events.push_back(VideoStreamEvent::SignalIdr);
        }

        Ok(())
    }

    pub fn request_idr(&mut self) {
        info!("requesting idr on behalf of the video decoder");

        // Push event
        self.events.push_back(VideoStreamEvent::SignalIdr);
    }
}

impl Debug for VideoStream {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "[VideoStream]")
    }
}

impl Drop for VideoStream {
    fn drop(&mut self) {
        info!("terminated video stream");
    }
}

impl UdpStream for VideoStream {
    type Event = VideoStreamEvent;

    fn poll_transmit(&mut self) -> Option<Transmit> {
        let data = self.ping_sender.poll_transmit()?;

        Some(Transmit {
            destination: self.addr,
            data,
        })
    }

    fn poll_timeout(&self) -> Option<Instant> {
        let idr_timeout = self.last_now + self.wait_until_idr();

        soonest(idr_timeout, self.ping_sender.poll_timeout())
    }

    fn poll_event(&mut self) -> Option<Self::Event> {
        self.events.pop_front()
    }

    fn handle_timeout(&mut self, now: Instant) -> Result<(), Error> {
        self.last_now = now;

        self.ping_sender.handle_timeout(now);
        self.update(now)?;

        Ok(())
    }

    fn handle_receive(&mut self, now: Instant, receive: Receive) -> Result<(), Error> {
        self.last_now = now;

        self.ping_sender.handle_timeout(now);

        if self.addr != receive.source {
            self.update(now)?;

            trace!(stream_addr = %self.addr, recv_addr = %receive.source, "received packet from non stream address");
            return Ok(());
        }

        if self.first_packet.is_none() {
            info!(now = %now, "received first video packet");

            self.first_packet = Some(now);
        }

        self.depayloader.handle_packet(receive.data)?;

        self.update(now)?;

        Ok(())
    }

    fn recv_buffer_hint(&self) -> Option<usize> {
        // See https://github.com/moonlight-stream/moonlight-common-c/blob/435bc6a5a4852c90cfb037de1378c0334ed36d8e/src/VideoStream.c#L331-L333
        Some(VIDEO_RECV_BUFFERED_PACKETS * self.depayloader.packet_size())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        packet::video_header_size,
        payloader::{VideoPayloader, VideoPayloaderConfig},
        *,
    };
    use crate::{
        ServerVersion, crypto::disabled::DisabledCryptoBackend, stream::video::VideoFormat,
    };
    use std::sync::Arc;

    fn video_stream() -> (VideoStream, VideoPayloader) {
        let addr = SocketAddr::from(([127, 0, 0, 1], 47998));
        let server_version = ServerVersion::new(7, 1, 431, -1);
        let packet_size = 10 + video_header_size(false);
        let stream = VideoStream::new(
            Instant::ZERO,
            VideoStreamConfig {
                addr,
                queue: VideoDepayloaderConfig {
                    packet_size,
                    format: VideoFormat::Av1Main8,
                    server_version,
                    encryption: None,
                },
                fps: 60,
                sunshine_ping: None,
            },
            Arc::new(DisabledCryptoBackend),
        );
        let payloader = VideoPayloader::new_unencrypted(VideoPayloaderConfig {
            server_version,
            packet_size,
            fec: None,
            max_data_shards_per_block: 100,
            encryption: None,
        });
        (stream, payloader)
    }

    fn receive_frame(stream: &mut VideoStream, payloader: &mut VideoPayloader, now: Instant) {
        while let Some(data) = payloader.poll_packet() {
            stream
                .handle_receive(
                    now,
                    Receive {
                        source: stream.addr,
                        data: &data,
                    },
                )
                .unwrap();
        }
    }

    #[test]
    fn a_missing_frame_starts_the_short_timeout_when_a_later_frame_arrives() {
        let (mut stream, mut payloader) = video_stream();
        let data = [7; 32];
        payloader
            .push_frame(0, None, ServerFrameType::Idr, &data)
            .unwrap();
        receive_frame(&mut stream, &mut payloader, Instant::ZERO);
        assert!(matches!(
            stream.poll_event(),
            Some(VideoStreamEvent::OnFrame(_))
        ));

        payloader
            .push_frame(1500, None, ServerFrameType::PFrame, &data)
            .unwrap();
        while payloader.poll_packet().is_some() {}
        payloader
            .push_frame(3000, None, ServerFrameType::PFrame, &data)
            .unwrap();
        let received_at = Instant::ZERO + Duration::from_millis(33);
        receive_frame(&mut stream, &mut payloader, received_at);
        assert_eq!(stream.wait_until_idr(), FULL_FRAME_RECEIVE_TIMEOUT);

        stream
            .handle_timeout(received_at + FULL_FRAME_RECEIVE_TIMEOUT)
            .unwrap();
        assert!(matches!(
            stream.poll_event(),
            Some(VideoStreamEvent::SignalIdr)
        ));
        assert_eq!(stream.wait_until_idr(), IDR_REQUEST_TIMEOUT);

        payloader
            .push_frame(4500, None, ServerFrameType::Idr, &data)
            .unwrap();
        receive_frame(
            &mut stream,
            &mut payloader,
            received_at + Duration::from_millis(120),
        );
        assert!(matches!(
            stream.poll_event(),
            Some(VideoStreamEvent::OnFrame(_))
        ));
        assert_eq!(stream.wait_until_idr(), STALL_TIMEOUT);
    }

    #[test]
    fn an_incomplete_expected_frame_starts_the_short_timeout_without_a_later_frame() {
        let (mut stream, mut payloader) = video_stream();
        let data = [7; 32];
        payloader
            .push_frame(0, None, ServerFrameType::Idr, &data)
            .unwrap();
        receive_frame(&mut stream, &mut payloader, Instant::ZERO);
        assert!(matches!(
            stream.poll_event(),
            Some(VideoStreamEvent::OnFrame(_))
        ));

        payloader
            .push_frame(1500, None, ServerFrameType::PFrame, &data)
            .unwrap();
        let packet = payloader.poll_packet().unwrap();
        let received_at = Instant::ZERO + Duration::from_millis(16);
        stream
            .handle_receive(
                received_at,
                Receive {
                    source: stream.addr,
                    data: &packet,
                },
            )
            .unwrap();
        assert_eq!(stream.wait_until_idr(), FULL_FRAME_RECEIVE_TIMEOUT);
    }
}
