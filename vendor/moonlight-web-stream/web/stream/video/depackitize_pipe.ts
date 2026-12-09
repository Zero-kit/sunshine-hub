import { ByteBuffer } from "../buffer"
import { Logger } from "../log"
import { Pipe, PipeInfo } from "../pipeline/index"
import { addPipePassthrough, DataPipe } from "../pipeline/pipes"
import { allVideoCodecs } from "../video"
import { DataVideoRenderer, VideoRendererSetup } from "./index"

export class DepacketizeVideoPipe implements DataPipe {
    static readonly pipeName = "DepacketizeVideoPipe"

    static readonly baseType = "videodata"
    static readonly type = "data"

    static async getInfo(): Promise<PipeInfo> {
        // no link
        return {
            environmentSupported: true,
            supportedVideoCodecs: allVideoCodecs()
        }
    }

    readonly implementationName: string

    private base: DataVideoRenderer

    private lastTimestampMicroseconds: number | null = null
    private buffer = new ByteBuffer(5)

    constructor(base: DataVideoRenderer, logger?: Logger) {
        this.implementationName = `depacketize_video -> ${base.implementationName}`
        this.base = base

        addPipePassthrough(this)
    }

    submitData(buffer: Uint8Array) {
        this.buffer.reset()

        this.buffer.putU8Array(buffer.slice(0, 5))

        this.buffer.flip()

        const frameType = this.buffer.getU8()
        const timestamp = this.buffer.getU32()

        // The u32 timestamp wraps after about 71 minutes. A large backward step indicates a reset.
        const delta = this.lastTimestampMicroseconds === null ? 0 : (timestamp - this.lastTimestampMicroseconds) >>> 0
        const duration = delta < 0x80000000 ? delta : 0
        this.base.submitDecodeUnit({
            type: frameType == 0 ? "delta" : "key",
            data: buffer.slice(5),
            durationMicroseconds: duration,
            timestampMicroseconds: timestamp,
        })
        this.lastTimestampMicroseconds = timestamp

        addPipePassthrough(this)
    }

    setup(setup: VideoRendererSetup) {
        if ("setup" in this.base && typeof this.base.setup == "function") {
            return this.base.setup(...arguments)
        }
    }

    getBase(): Pipe | null {
        return this.base
    }
}
