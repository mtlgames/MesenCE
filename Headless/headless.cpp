// C ABI over the Mesen core for the mesen-headless host (src/main.rs). One emulator per process, every call on the
// caller's thread: no emulation, video decode, render or audio threads, and no debugger unless a Lua script loads.
#include "pch.h"
#include <fstream>
#include "Shared/Emulator.h"
#include "Shared/EmuSettings.h"
#include "Shared/KeyManager.h"
#include "Shared/BaseControlManager.h"
#include "Shared/BaseControlDevice.h"
#include "Shared/SaveStateManager.h"
#include "Shared/DebuggerRequest.h"
#include "Shared/Interfaces/IConsole.h"
#include "Shared/Interfaces/IInputProvider.h"
#include "Shared/Video/BaseVideoFilter.h"
#include "Debugger/Debugger.h"
#include "Debugger/ScriptManager.h"
#include "Utilities/FolderUtilities.h"
#include "Utilities/PNGHelper.h"
#include "Utilities/VirtualFile.h"

static Emulator* _emu = nullptr;

// Port 1 pad. The host's poll callback runs on every input poll (as Lua's inputPolled did) and sets the buttons.
struct Pad : IInputProvider
{
	vector<uint8_t> held;
	void (*onPoll)() = nullptr;

	bool SetInput(BaseControlDevice* device) override
	{
		if(device->GetPort() != 0) {
			return false;
		}
		if(onPoll) {
			onPoll();
		}
		for(uint8_t b : held) {
			device->SetBitValue(b, true);
		}
		return true;
	}
};
static Pad _pad;

extern "C" {

void mh_init(const char* home, const char* saves, const char* firmware)
{
	std::cout.rdbuf(nullptr);  //the debugger prints every uninitialized read; errors reach the host's own stdout
	FolderUtilities::SetHomeFolder(home);
	FolderUtilities::SetFolderOverrides(saves, home, home, firmware);
	_emu = new Emulator();
	_emu->SetHeadless();
	_emu->Initialize(false);
	EmuSettings* s = _emu->GetSettings();
	KeyManager::SetSettings(s);

	// The GUI's defaults where they differ from the core's (UI/Config/*.cs), plus what emu.py forced for --testRunner
	SnesConfig& snes = s->GetSnesConfig();
	snes.Port1.Type = ControllerType::SnesController;
	snes.SpcClockSpeedAdjustment = 40;
	snes.Overscan.Top = 7;
	snes.Overscan.Bottom = 8;
	snes.RamPowerOnState = RamState::AllZeros;  // random power-on RAM made one route diverge run to run
	snes.DisableFrameSkipping = true;           // a skipped render left an older frame in the shot
	s->GetGbaConfig().DisableFrameSkipping = true;
	PreferencesConfig& pref = s->GetPreferences();
	pref.RewindBufferSize = 0;
	pref.AutoSaveStateDelay = 0;
	DebugConfig& dbg = s->GetDebugConfig();
	dbg.ScriptAllowIoOsAccess = true;
	dbg.ScriptTimeout = 30;
	s->SetFlag(EmulationFlags::MaximumSpeed);
}

bool mh_load_rom(const char* path)
{
	if(!_emu->LoadRom(VirtualFile(path), VirtualFile())) {
		return false;
	}
	_emu->GetConsoleUnsafe()->GetControlManager()->RegisterInputProvider(&_pad);
	return true;
}

void mh_on_poll(void (*cb)())
{
	_pad.onPoll = cb;
}

// spec: "-" (nothing) or "a+start+up". Returns false on a name port 1's controller doesn't have.
bool mh_pad(const char* spec)
{
	_pad.held.clear();
	string s = spec;
	if(s == "-") {
		return true;
	}
	vector<DeviceButtonName> names = _emu->GetConsoleUnsafe()->GetControlManager()->GetControlDevice(0)->GetKeyNameAssociations();
	size_t start = 0;
	while(start <= s.size()) {
		size_t end = s.find('+', start);
		string name = s.substr(start, end == string::npos ? string::npos : end - start);
		auto it = std::find_if(names.begin(), names.end(), [&](DeviceButtonName& b) { return b.Name == name && !b.IsNumeric; });
		if(it == names.end()) {
			_pad.held.clear();
			return false;
		}
		_pad.held.push_back((uint8_t)it->ButtonId);
		if(end == string::npos) {
			break;
		}
		start = end + 1;
	}
	return true;
}

// Runs one frame; true once a script called emu.stop (the code: mh_stop_code).
bool mh_run_frame()
{
	_emu->RunHeadlessFrame();
	return _emu->IsStopRequested();
}

// Frames ended so far, counted where Lua's endFrame event fires: before the end-of-frame input poll
uint32_t mh_frame_count()
{
	return _emu->GetHeadlessFrameCount();
}

int32_t mh_stop_code()
{
	return _emu->GetStopCode();
}

// The frame the PPU just finished, through the console's default filter: the pixels Lua's emu.getScreenBuffer gave.
bool mh_shot(const char* path)
{
	PpuFrameInfo frame = _emu->GetPpuFrame();
	unique_ptr<BaseVideoFilter> filter(_emu->GetVideoFilter());
	FrameInfo base;
	base.Width = frame.Width;
	base.Height = frame.Height;
	filter->SetBaseFrameInfo(base);
	FrameInfo size = filter->SendFrame((uint16_t*)frame.FrameBuffer, _emu->GetFrameCount(), _emu->GetFrameCount() & 0x01, nullptr, false);
	return PNGHelper::WritePNG(path, filter->GetOutputBuffer(), size.Width, size.Height);
}

bool mh_save_state(const char* path)
{
	std::ofstream f(path, std::ios::binary);
	_emu->GetSaveStateManager()->SaveState(f);
	return (bool)f;
}

bool mh_load_state(const char* path)
{
	std::ifstream f(path, std::ios::binary);
	if(!f) {
		return false;
	}
	string d((std::istreambuf_iterator<char>(f)), std::istreambuf_iterator<char>());
	uint32_t own = _emu->GetSettings()->GetVersion();
	if(d.size() >= 7 && d.compare(0, 3, "MSS") == 0 && *(uint32_t*)&d[3] > own) {
		// A newer Mesen's state: the core refuses it outright; the formats rarely change, so try it as ours
		fprintf(stderr, "warning: %s is from a newer Mesen: loading it as this version's\n", path);
		memcpy(&d[3], &own, 4);
	}
	std::stringstream ss(d);
	return _emu->GetSaveStateManager()->LoadState(ss);
}

// Loads a Lua script (starts the debugger, so every memory access is hooked from here on). Returns its id, or -1.
int32_t mh_load_script(const char* path, const char* dir, const char* content)
{
	DebuggerRequest req = _emu->GetDebugger(true);
	Debugger* dbg = req.GetDebugger();
	return dbg ? dbg->GetScriptManager()->LoadScript(path, dir, content, -1) : -1;
}

// Stops the game (writes its battery save) and releases the emulator.
void mh_release()
{
	_emu->Stop(false, true, true);
	_emu->Release();
}

}
