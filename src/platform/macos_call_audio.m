// Native duplex audio, confined to the finite calling helper.
//
// One Voice Processing I/O unit captures the microphone and plays the call, so
// Apple's echo canceller sees exactly what the speaker plays. The microphone is
// the unit's input element (1) and the speaker its output element (0), both set
// before initialization, as Apple documents and Chromium's macOS capture does.
// AVAudioEngine's voice processing was measured on an iMac to leave about 10 dB
// more echo, and reports a variable multichannel input format.
#import <AVFoundation/AVFoundation.h>
#import <AudioToolbox/AudioToolbox.h>
#import <CoreAudio/CoreAudio.h>
#include <math.h>
#include <stdatomic.h>
#include <stdlib.h>

enum { OUTPUT_ELEMENT = 0, INPUT_ELEMENT = 1, FRAME = 960, RING = 4096 };

static AudioDeviceID callDevice(const char *utf8, BOOL input) {
    AudioDeviceID device = kAudioObjectUnknown;
    if (utf8 && utf8[0]) {
        CFStringRef uid = (__bridge CFStringRef)[NSString stringWithUTF8String:utf8];
        AudioValueTranslation value = {&uid, sizeof(uid), &device, sizeof(device)};
        UInt32 size = sizeof(value);
        AudioObjectPropertyAddress address = {kAudioHardwarePropertyTranslateUIDToDevice,
            kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
        if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &address, 0, NULL, &size, &value) != noErr) return kAudioObjectUnknown;
    } else {
        UInt32 size = sizeof(device);
        AudioObjectPropertyAddress address = {input ? kAudioHardwarePropertyDefaultInputDevice : kAudioHardwarePropertyDefaultOutputDevice,
            kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
        if (AudioObjectGetPropertyData(kAudioObjectSystemObject, &address, 0, NULL, &size, &device) != noErr) return kAudioObjectUnknown;
    }
    return device;
}

// Single-producer single-consumer float ring; the realtime side never locks or
// allocates. A full ring drops the newest samples instead of adding latency.
typedef struct {
    float samples[RING];
    _Atomic uint32_t head; // written by the producer
    _Atomic uint32_t tail; // written by the consumer
} Ring;
static uint32_t ringCount(Ring *ring) {
    return atomic_load_explicit(&ring->head, memory_order_acquire) - atomic_load_explicit(&ring->tail, memory_order_acquire);
}
static void ringPush(Ring *ring, const float *samples, uint32_t count) {
    uint32_t head = atomic_load_explicit(&ring->head, memory_order_relaxed);
    uint32_t tail = atomic_load_explicit(&ring->tail, memory_order_acquire);
    if (head - tail + count > RING) return;
    for (uint32_t i = 0; i < count; i++) ring->samples[(head + i) % RING] = samples[i];
    atomic_store_explicit(&ring->head, head + count, memory_order_release);
}
static uint32_t ringPop(Ring *ring, float *samples, uint32_t count) {
    uint32_t tail = atomic_load_explicit(&ring->tail, memory_order_relaxed);
    uint32_t head = atomic_load_explicit(&ring->head, memory_order_acquire);
    uint32_t available = head - tail < count ? head - tail : count;
    for (uint32_t i = 0; i < available; i++) samples[i] = ring->samples[(tail + i) % RING];
    atomic_store_explicit(&ring->tail, tail + available, memory_order_release);
    return available;
}

// Consumer side: forget the oldest samples.
static void ringSkip(Ring *ring, uint32_t count) {
    atomic_fetch_add_explicit(&ring->tail, count, memory_order_release);
}

typedef struct {
    AudioUnit unit;
    Ring capture;
    Ring playout;
    float inputGain;
    float outputGain;
    float scratch[RING];
    _Atomic bool failed;
    bool initialized;
} CallAudio;

static OSStatus captured(void *context, AudioUnitRenderActionFlags *flags, const AudioTimeStamp *time,
    UInt32 element, UInt32 frames, AudioBufferList *unused) {
    (void)element; (void)unused;
    CallAudio *audio = context;
    if (frames > RING) { atomic_store(&audio->failed, true); return kAudio_ParamError; }
    AudioBufferList list = {1, {{1, frames * sizeof(float), audio->scratch}}};
    OSStatus status = AudioUnitRender(audio->unit, flags, time, INPUT_ELEMENT, frames, &list);
    if (status != noErr) { atomic_store(&audio->failed, true); return status; }
    ringPush(&audio->capture, audio->scratch, frames);
    return noErr;
}

static OSStatus render(void *context, AudioUnitRenderActionFlags *flags, const AudioTimeStamp *time,
    UInt32 element, UInt32 frames, AudioBufferList *data) {
    (void)time; (void)element;
    CallAudio *audio = context;
    float *out = data->mBuffers[0].mData;
    UInt32 capacity = data->mBuffers[0].mDataByteSize / sizeof(float);
    if (frames > capacity) frames = capacity;
    uint32_t played = ringPop(&audio->playout, out, frames);
    for (uint32_t i = 0; i < played; i++) out[i] *= audio->outputGain;
    for (uint32_t i = played; i < frames; i++) out[i] = 0;
    if (played == 0) *flags |= kAudioUnitRenderAction_OutputIsSilence;
    return noErr;
}

static void callAudioFree(CallAudio *audio) {
    if (!audio) return;
    if (audio->unit) {
        // Stopping waits for the callbacks, so the state outlives them.
        AudioOutputUnitStop(audio->unit);
        if (audio->initialized) AudioUnitUninitialize(audio->unit);
        AudioComponentInstanceDispose(audio->unit);
    }
    free(audio);
}

static BOOL microphoneAllowed(void) {
    if (![NSBundle.mainBundle objectForInfoDictionaryKey:@"NSMicrophoneUsageDescription"]) return NO;
    AVAuthorizationStatus permission = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
    if (permission == AVAuthorizationStatusNotDetermined) {
        dispatch_semaphore_t ready = dispatch_semaphore_create(0);
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeAudio completionHandler:^(BOOL granted) {
            (void)granted; dispatch_semaphore_signal(ready);
        }];
        if (dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 60LL * NSEC_PER_SEC))) return NO;
        permission = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeAudio];
    }
    return permission == AVAuthorizationStatusAuthorized;
}

void *heya_call_audio_new(const char *input, const char *output, float inputGain, float outputGain, int *error) { @autoreleasepool {
    *error = 7;
    AudioDeviceID microphone = callDevice(input, YES);
    if (microphone == kAudioObjectUnknown) return NULL;
    *error = 5;
    AudioDeviceID speaker = callDevice(output, NO);
    if (speaker == kAudioObjectUnknown) return NULL;
    *error = 8;
    if (!microphoneAllowed()) return NULL;
    *error = 6;
    AudioComponentDescription description = {kAudioUnitType_Output, kAudioUnitSubType_VoiceProcessingIO,
        kAudioUnitManufacturer_Apple, 0, 0};
    AudioComponent component = AudioComponentFindNext(NULL, &description);
    if (!component) return NULL;
    CallAudio *audio = calloc(1, sizeof(CallAudio));
    if (!audio) return NULL;
    audio->inputGain = inputGain;
    audio->outputGain = outputGain;
    if (AudioComponentInstanceNew(component, &audio->unit) != noErr) { audio->unit = NULL; callAudioFree(audio); return NULL; }
    AudioUnit unit = audio->unit;
    // The SDK's PCM contract: 16 kHz mono. The unit converts to the devices.
    AudioStreamBasicDescription pcm = {16000, kAudioFormatLinearPCM,
        kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked | kAudioFormatFlagIsNonInterleaved,
        sizeof(float), 1, sizeof(float), 1, 32, 0};
    AURenderCallbackStruct capture = {captured, audio};
    AURenderCallbackStruct playback = {render, audio};
    if (AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global,
            INPUT_ELEMENT, &microphone, sizeof(microphone)) != noErr ||
        AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global,
            OUTPUT_ELEMENT, &speaker, sizeof(speaker)) != noErr ||
        AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output,
            INPUT_ELEMENT, &pcm, sizeof(pcm)) != noErr ||
        AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input,
            OUTPUT_ELEMENT, &pcm, sizeof(pcm)) != noErr ||
        AudioUnitSetProperty(unit, kAudioOutputUnitProperty_SetInputCallback, kAudioUnitScope_Global,
            INPUT_ELEMENT, &capture, sizeof(capture)) != noErr ||
        AudioUnitSetProperty(unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input,
            OUTPUT_ELEMENT, &playback, sizeof(playback)) != noErr) {
        callAudioFree(audio);
        return NULL;
    }
    // Other apps keep their volume during a call (macOS 14 and later).
    if (@available(macOS 14.0, *)) {
        AUVoiceIOOtherAudioDuckingConfiguration ducking = {false, kAUVoiceIOOtherAudioDuckingLevelMin};
        AudioUnitSetProperty(unit, kAUVoiceIOProperty_OtherAudioDuckingConfiguration,
            kAudioUnitScope_Global, 0, &ducking, sizeof(ducking));
    }
    if (AudioUnitInitialize(unit) != noErr) { callAudioFree(audio); return NULL; }
    audio->initialized = true;
    if (AudioOutputUnitStart(unit) != noErr) { callAudioFree(audio); return NULL; }
    *error = 0;
    return audio;
} }

static BOOL running(CallAudio *audio) {
    UInt32 running = 0, size = sizeof(running);
    return !atomic_load(&audio->failed) &&
        AudioUnitGetProperty(audio->unit, kAudioOutputUnitProperty_IsRunning, kAudioUnitScope_Global,
            0, &running, &size) == noErr && running;
}

int heya_call_audio_read(void *handle, int16_t *pcm, uint32_t count) {
    CallAudio *audio = handle;
    if (!audio || !pcm || count != FRAME) return -1;
    if (!running(audio)) return -1;
    uint32_t backlog = ringCount(&audio->capture);
    if (backlog < count) return 0;
    // Stale microphone audio must never queue: keep the newest frame or so.
    if (backlog > 3 * FRAME) ringSkip(&audio->capture, backlog - FRAME - FRAME / 2);
    float samples[FRAME];
    ringPop(&audio->capture, samples, count);
    for (uint32_t i = 0; i < count; i++) {
        float value = samples[i] * audio->inputGain;
        if (!isfinite(value)) return -1;
        pcm[i] = (int16_t)lrintf(fminf(1, fmaxf(-1, value)) * 32767);
    }
    return (int)count;
}

int heya_call_audio_write(void *handle, const int16_t *pcm, uint32_t count) {
    CallAudio *audio = handle;
    if (!audio || !pcm || count == 0 || count > RING || !running(audio)) return 0;
    // At most three call frames wait to be played; later ones are dropped.
    if (ringCount(&audio->playout) + count > 3 * FRAME) return 1;
    float samples[RING];
    for (uint32_t i = 0; i < count; i++) samples[i] = (float)pcm[i] / 32768;
    ringPush(&audio->playout, samples, count);
    return 1;
}

void heya_call_audio_free(void *handle) {
    callAudioFree(handle);
}
