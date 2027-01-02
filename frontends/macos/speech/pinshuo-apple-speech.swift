// Apple's on-device recognizer behind a pipe (decision 0093): 16 kHz s16le mono PCM on stdin until it closes, the text on stdout. macOS 26 or later.
// Chinese (zh-CN), which also takes mixed Chinese and English. Nothing of the audio or the text is written or logged.
import AVFoundation
import Foundation
import Speech

@main
struct Main {
    static func main() async {
        do {
            let pcm = FileHandle.standardInput.readDataToEndOfFile()
            print(try await recognize(pcm))
        } catch {
            exit(1)
        }
    }

    static func recognize(_ pcm: Data) async throws -> String {
        let frames = AVAudioFrameCount(pcm.count / 2)
        guard frames > 0,
              let input = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: false),
              let buffer = AVAudioPCMBuffer(pcmFormat: input, frameCapacity: frames) else { return "" }
        buffer.frameLength = frames
        pcm.withUnsafeBytes { raw in
            _ = memcpy(buffer.int16ChannelData![0], raw.baseAddress!, Int(frames) * 2)
        }

        let module = SpeechTranscriber(locale: Locale(identifier: "zh-CN"), preset: .transcription)
        if let request = try await AssetInventory.assetInstallationRequest(supporting: [module]) {
            try await request.downloadAndInstall()
        }
        let wanted = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [module]) ?? input
        let audio = try convert(buffer, to: wanted)

        let analyzer = SpeechAnalyzer(modules: [module])
        let reader = Task { try await module.results.reduce(into: "") { $0 += String($1.text.characters) } }
        let (stream, feed) = AsyncStream<AnalyzerInput>.makeStream()
        feed.yield(AnalyzerInput(buffer: audio))
        feed.finish()
        if let last = try await analyzer.analyzeSequence(stream) {
            try await analyzer.finalizeAndFinish(through: last)
        } else {
            await analyzer.cancelAndFinishNow()
        }
        return try await reader.value
    }

    static func convert(_ buffer: AVAudioPCMBuffer, to format: AVAudioFormat) throws -> AVAudioPCMBuffer {
        if buffer.format == format { return buffer }
        let frames = AVAudioFrameCount(Double(buffer.frameLength) * format.sampleRate / buffer.format.sampleRate) + 1024
        guard let converter = AVAudioConverter(from: buffer.format, to: format),
              let out = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: frames) else { throw CocoaError(.featureUnsupported) }
        var given = false
        var failure: NSError?
        converter.convert(to: out, error: &failure) { _, status in
            if given {
                status.pointee = .endOfStream
                return nil
            }
            given = true
            status.pointee = .haveData
            return buffer
        }
        if let failure { throw failure }
        return out
    }
}
