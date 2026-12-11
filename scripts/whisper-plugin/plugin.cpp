// The whisper transcription plugin: `pluginhost <pkg> <wav>` → transcript on stdout.
//
// Why this shape: on Android the app may not `execve` anything from its data
// directory, but `dlopen` there is allowed — so a transcription engine is a
// library with `plugin_main`, and `pluginhost` (which lives in the APK's
// nativeLibraryDir, the one executable place) is the only process involved.
// The daemon hands the recording's path in `argv[1]` and reads stdout; stderr
// is diagnostics and non-zero is a failure (see `packages.rs::transcribe_audio`).
//
// The model rides inside the package (`model/ggml-tiny.bin`): a downloaded
// engine without weights is a button that can only fail. `PLUGIN_DIR` is the
// installed package root, which is how the rest of the plugins find their trees.

#include "whisper.h"

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

namespace {

// One WAV, the way the app records it: RIFF/WAVE, mono, 16 kHz, 16-bit PCM.
// Anything else is refused rather than silently transcribed into noise — a
// wrong-rate buffer still "works" and produces garbage, which is worse than an
// error the page can show.
struct Wav {
    std::vector<float> samples;
};

bool read_chunk(FILE *f, char id[4], std::uint32_t &size) {
    std::uint8_t header[8];
    if (std::fread(header, 1, 8, f) != 8) return false;
    std::memcpy(id, header, 4);
    size = static_cast<std::uint32_t>(header[4]) | (static_cast<std::uint32_t>(header[5]) << 8) |
           (static_cast<std::uint32_t>(header[6]) << 16) | (static_cast<std::uint32_t>(header[7]) << 24);
    return true;
}

bool load_wav(const char *path, Wav &wav) {
    FILE *f = std::fopen(path, "rb");
    if (!f) {
        std::fprintf(stderr, "whisper: cannot open %s\n", path);
        return false;
    }
    char id[4];
    std::uint32_t size = 0;
    if (!read_chunk(f, id, size) || std::memcmp(id, "RIFF", 4) != 0) {
        std::fprintf(stderr, "whisper: not a RIFF file\n");
        std::fclose(f);
        return false;
    }
    std::uint32_t file_size = size;
    (void)file_size;
    if (!read_chunk(f, id, size) || std::memcmp(id, "WAVE", 4) != 0) {
        std::fprintf(stderr, "whisper: not a WAVE file\n");
        std::fclose(f);
        return false;
    }
    unsigned channels = 0;
    unsigned rate = 0;
    unsigned bits = 0;
    bool have_fmt = false;
    for (;;) {
        if (!read_chunk(f, id, size)) {
            std::fprintf(stderr, "whisper: truncated wav\n");
            std::fclose(f);
            return false;
        }
        if (std::memcmp(id, "fmt ", 4) == 0) {
            if (size < 16) break;
            std::vector<std::uint8_t> fmt(size);
            if (std::fread(fmt.data(), 1, size, f) != size) break;
            std::uint16_t format = static_cast<std::uint16_t>(fmt[0]) | (static_cast<std::uint16_t>(fmt[1]) << 8);
            channels = static_cast<unsigned>(fmt[2] | (fmt[3] << 8));
            rate = static_cast<unsigned>(fmt[4] | (fmt[5] << 8) | (fmt[6] << 16) | (static_cast<unsigned>(fmt[7]) << 24));
            bits = static_cast<unsigned>(fmt[14] | (fmt[15] << 8));
            if (format != 1) {
                std::fprintf(stderr, "whisper: unsupported wav format %u\n", format);
                break;
            }
            have_fmt = true;
        } else if (std::memcmp(id, "data", 4) == 0) {
            if (!have_fmt || channels == 0 || rate != 16000 || bits != 16) {
                std::fprintf(stderr, "whisper: expected 16 kHz mono 16-bit PCM, got rate=%u ch=%u bits=%u\n", rate, channels, bits);
                break;
            }
            std::vector<std::int16_t> raw(size / 2);
            if (std::fread(raw.data(), 2, raw.size(), f) != raw.size()) break;
            if (channels == 1) {
                wav.samples.resize(raw.size());
                for (size_t i = 0; i < raw.size(); i++) wav.samples[i] = static_cast<float>(raw[i]) / 32768.0f;
            } else {
                wav.samples.resize(raw.size() / channels);
                for (size_t i = 0; i < wav.samples.size(); i++) {
                    float sum = 0.0f;
                    for (unsigned c = 0; c < channels; c++) sum += static_cast<float>(raw[i * channels + c]);
                    wav.samples[i] = sum / (32768.0f * static_cast<float>(channels));
                }
            }
            std::fclose(f);
            return !wav.samples.empty();
        } else {
            if (size == 0) break;
            if (std::fseek(f, static_cast<long>(size), SEEK_CUR) != 0) break;
        }
    }
    std::fclose(f);
    return false;
}

}  // namespace

extern "C" int plugin_main(int argc, char **argv) {
    // `argv[0]` is the package name (pluginhost contract), `argv[1]` the wav.
    if (argc < 2) {
        std::fprintf(stderr, "whisper: missing recording path\n");
        return 2;
    }
    const char *dir = std::getenv("PLUGIN_DIR");
    if (dir == nullptr || *dir == '\0') {
        std::fprintf(stderr, "whisper: PLUGIN_DIR is not set\n");
        return 2;
    }
    std::string model = std::string(dir) + "/model/ggml-tiny.bin";
    FILE *probe = std::fopen(model.c_str(), "rb");
    if (probe == nullptr) {
        std::fprintf(stderr, "whisper: model missing at %s\n", model.c_str());
        return 2;
    }
    std::fclose(probe);

    Wav wav;
    if (!load_wav(argv[1], wav)) return 3;

    whisper_context_params cparams = whisper_context_default_params();
    cparams.use_gpu = false;
    whisper_context *ctx = whisper_init_from_file_with_params(model.c_str(), cparams);
    if (ctx == nullptr) {
        std::fprintf(stderr, "whisper: cannot load the model\n");
        return 4;
    }

    whisper_full_params wparams = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    wparams.print_progress = false;
    wparams.print_realtime = false;
    wparams.print_special = false;
    wparams.print_timestamps = false;
    wparams.translate = false;
    wparams.no_context = true;
    wparams.single_segment = false;
    wparams.n_threads = 4;
    wparams.language = nullptr;  // auto-detect; the phone records whatever the person speaks
    if (whisper_full(ctx, wparams, wav.samples.data(), static_cast<int>(wav.samples.size())) != 0) {
        std::fprintf(stderr, "whisper: transcription failed\n");
        whisper_free(ctx);
        return 5;
    }

    // stdout is the transcript, exactly as `transcribe_audio` reads it.
    const int segments = whisper_full_n_segments(ctx);
    for (int i = 0; i < segments; i++) {
        const char *text = whisper_full_get_segment_text(ctx, i);
        if (text != nullptr) std::fputs(text, stdout);
    }
    std::fputc('\n', stdout);
    std::fflush(stdout);
    whisper_free(ctx);
    return 0;
}
