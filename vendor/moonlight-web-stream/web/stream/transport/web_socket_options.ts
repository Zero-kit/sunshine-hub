import type { Settings } from "../../component/settings_menu"
import type { TransportOptions } from "./index"

type Codec = Settings["videoCodec"]
type ReadOptions = (codec: Codec, hdr: boolean) => Promise<TransportOptions | null>

function usableWebSocketOptions(options: TransportOptions | null): TransportOptions | null {
    if (!options) return null

    const supportedCodecs = {
        ...options.supportedCodecs,
        av1Main8: false,
        av1Main10: false,
        av1High8444: false,
        av1High10444: false,
    }
    if (!Object.values(supportedCodecs).some(Boolean)) return null
    return { ...options, supportedCodecs }
}

export async function chooseWebSocketOptions(
    codec: Codec,
    hdr: boolean,
    allowH264: boolean,
    readOptions: ReadOptions,
): Promise<{ options: TransportOptions, fallback: boolean } | null> {
    const requested = usableWebSocketOptions(await readOptions(codec, hdr))
    if (requested) return { options: requested, fallback: false }
    if (!allowH264 || codec === "h264") return null

    const compatible = usableWebSocketOptions(await readOptions("h264", false))
    return compatible ? { options: compatible, fallback: true } : null
}
