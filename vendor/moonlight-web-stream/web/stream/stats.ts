import type { StreamStatsClientboundMessage } from "../api_bindings"
import { globalObject } from "../util"
import { Logger } from "./log"
import { Pipe } from "./pipeline/index"
import { Transport } from "./transport/index"

export type StatValue = string | number
const RELAY_STATS_STALE_MS = 3000

export class RelayStats {
    private values: Record<string, StatValue> = {}
    private receivedAt = -Infinity

    update(message: StreamStatsClientboundMessage) {
        const now = performance.now()
        if ("RelayStream" in message) {
            const { video_fps, rtt_ms, rtt_variance_ms, ws_skipped_frames, ws_queue_delay_ms } = message.RelayStream
            this.values = { relayVideoFps: video_fps }
            if (rtt_ms != null) this.values.hostToRelayRttMs = rtt_ms
            if (rtt_variance_ms != null) this.values.hostToRelayRttVarianceMs = rtt_variance_ms
            if (ws_skipped_frames != null) this.values.wsSkippedFrames = ws_skipped_frames
            if (ws_queue_delay_ms != null) this.values.wsQueueDelayMs = ws_queue_delay_ms
        } else if ("RelayRtt" in message) {
            if (this.values.relayVideoFps != null && now - this.receivedAt < RELAY_STATS_STALE_MS) return
            const { rtt_ms, rtt_variance_ms } = message.RelayRtt
            this.values = { hostToRelayRttMs: rtt_ms, hostToRelayRttVarianceMs: rtt_variance_ms }
        } else {
            return
        }
        this.receivedAt = now
    }

    read(): Record<string, StatValue> {
        return performance.now() - this.receivedAt < RELAY_STATS_STALE_MS ? { ...this.values } : {}
    }
}

export type StreamStatsData = {
    videoPipeline: string | null
    audioPipeline: string | null
    transport: Record<string, StatValue>
    video: Record<string, StatValue>
    audio: Record<string, StatValue>
}

function num(value: number | null | undefined, suffix?: string): string | null {
    if (value == null) {
        return null
    } else {
        return `${value.toFixed(2)}${suffix ?? ""}`
    }
}

export function streamStatsToText(statsData: StreamStatsData): string {
    let text = `stats:
video pipeline: ${statsData.videoPipeline}
audio pipeline: ${statsData.audioPipeline}
`
    for (const key in statsData.transport) {
        const value = statsData.transport[key]
        let valuePretty = value

        if (typeof value == "number" && key.endsWith("Ms")) {
            valuePretty = `${num(value, "ms")}`
        }

        text += `${key}: ${valuePretty}\n`
    }

    for (const key in statsData.video) {
        const value = statsData.video[key]
        let valuePretty = value

        if (typeof value == "number" && key.endsWith("Ms")) {
            valuePretty = `${num(value, "ms")}`
        }

        text += `${key}: ${valuePretty}\n`
    }

    for (const key in statsData.audio) {
        const value = statsData.audio[key]
        let valuePretty = value

        if (typeof value == "number" && key.endsWith("Ms")) {
            valuePretty = `${num(value, "ms")}`
        }

        text += `${key}: ${valuePretty}\n`
    }

    return text
}

export class StreamStats {

    private logger: Logger | null = null

    private enabled: boolean = false
    private transport: Transport | null = null
    private updateIntervalId: number | null = null

    private videoPipe: Pipe | null = null
    private audioPipe: Pipe | null = null
    private statsData: StreamStatsData = {
        videoPipeline: null,
        audioPipeline: null,
        transport: {},
        video: {},
        audio: {}
    }

    constructor(logger?: Logger) {
        if (logger) {
            this.logger = logger
        }
    }

    setTransport(transport: Transport) {
        this.transport = transport
    }
    setEnabled(enabled: boolean) {
        this.enabled = enabled

        this.checkEnabled()
    }
    isEnabled(): boolean {
        return this.enabled
    }
    toggle() {
        this.setEnabled(!this.isEnabled())
    }

    private checkEnabled() {
        if (this.enabled && this.updateIntervalId == null) {
            this.updateIntervalId = globalObject().setInterval(this.updateLocalStats.bind(this), 100)
        } else if (!this.enabled && this.updateIntervalId != null) {
            globalObject().clearInterval(this.updateIntervalId)
            this.updateIntervalId = null
        }
    }

    private async updateLocalStats() {
        Promise.all([
            this.updateTransportStats(),
            this.updateVideoStats(),
            this.updateAudioStats(),
        ])
    }
    private async updateTransportStats() {
        if (!this.transport) {
            console.debug("Cannot query stats without transport")
            return
        }

        const stats = await this.transport?.getStats()
        for (const key in stats) {
            const value = stats[key]

            this.statsData.transport[key] = value
        }
    }
    private async updateVideoStats() {
        const stats = {}

        if (this.videoPipe && this.videoPipe.reportStats) {
            this.videoPipe.reportStats(stats)
        }

        this.statsData.video = stats
    }
    private async updateAudioStats() {
        const stats = {}

        if (this.audioPipe && this.audioPipe.reportStats) {
            this.audioPipe.reportStats(stats)
        }

        this.statsData.audio = stats
    }

    setVideoPipeline(name: string, pipe: Pipe | null) {
        this.statsData.videoPipeline = name
        this.videoPipe = pipe
    }
    setAudioPipeline(name: string, pipe: Pipe | null) {
        this.statsData.audioPipeline = name
        this.audioPipe = pipe
    }

    getCurrentStats(): StreamStatsData {
        const data = {}
        Object.assign(data, this.statsData)
        return data as StreamStatsData
    }
}
