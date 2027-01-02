// Apple's on-device recognizers (macOS 26 or later) over the synthetic corpus. Output as ondevice.py writes it.
//   apple            SpeechTranscriber, no vocabulary interface
//   apple-dictation  DictationTranscriber; --hotwords passes the corpus hotwords as contextual strings
// Build: swiftc -O -parse-as-library apple_recognize.swift -o <somewhere>/apple_recognize
// Usage: apple_recognize <synth.py output dir> apple|apple-dictation [--hotwords <hotword file>]
import AVFoundation
import Foundation
import Speech

struct Clip: Decodable { let clip: String }

@main
struct Main {
    static func main() async throws {
        let args = CommandLine.arguments
        let dir = URL(fileURLWithPath: args[1])
        let engine = args[2]
        var words: [String] = []
        if args.count > 4, args[3] == "--hotwords" {
            words = try String(contentsOfFile: args[4], encoding: .utf8)
                .split(separator: "\n").map(String.init).filter { !$0.hasPrefix("#") }
        }
        let name = engine + (words.isEmpty ? "" : "+hotwords")
        let out = dir.appendingPathComponent("ondevice")
        try FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
        let clips = try String(contentsOf: dir.appendingPathComponent("clips.jsonl"), encoding: .utf8)
            .split(separator: "\n").map { try JSONDecoder().decode(Clip.self, from: Data($0.utf8)) }
        let locale = Locale(identifier: "zh-CN")
        var lines = ""
        var seconds = 0.0
        var audio = 0.0
        for clip in clips {
            let file = try AVAudioFile(forReading: dir.appendingPathComponent("wav/\(clip.clip).wav"))
            audio += Double(file.length) / file.processingFormat.sampleRate
            let start = Date()
            let text: String
            if engine == "apple" {
                let module = SpeechTranscriber(locale: locale, preset: .transcription)
                try await install([module])
                let reader = Task { try await module.results.reduce(into: "") { $0 += String($1.text.characters) } }
                try await analyze(file, [module], AnalysisContext())
                text = try await reader.value
            } else {
                let module = DictationTranscriber(locale: locale, preset: .longDictation)
                try await install([module])
                let context = AnalysisContext()
                context.contextualStrings[.general] = words
                let reader = Task { try await module.results.reduce(into: "") { $0 += String($1.text.characters) } }
                try await analyze(file, [module], context)
                text = try await reader.value
            }
            seconds += Date().timeIntervalSince(start)
            let row = try JSONSerialization.data(withJSONObject: ["clip": clip.clip, "text": text], options: [.sortedKeys])
            lines += String(decoding: row, as: UTF8.self) + "\n"
        }
        try lines.write(to: out.appendingPathComponent("\(name).jsonl"), atomically: true, encoding: .utf8)
        // The model runs in a system service, so this process's memory says nothing about it.
        let meta = "{\"rtf\": \((seconds / audio * 1000).rounded() / 1000)}"
        try meta.write(to: out.appendingPathComponent("\(name).meta.json"), atomically: true, encoding: .utf8)
        print(name, meta)
    }

    static func install(_ modules: [any SpeechModule]) async throws {
        if let request = try await AssetInventory.assetInstallationRequest(supporting: modules) {
            try await request.downloadAndInstall()
        }
    }

    static func analyze(_ file: AVAudioFile, _ modules: [any SpeechModule], _ context: AnalysisContext) async throws {
        let analyzer = SpeechAnalyzer(modules: modules)
        try await analyzer.setContext(context)
        if let last = try await analyzer.analyzeSequence(from: file) {
            try await analyzer.finalizeAndFinish(through: last)
        } else {
            await analyzer.cancelAndFinishNow()
        }
    }
}
