import { useEffect, useRef, useState } from "react";
import { api } from "@/api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { usePoll } from "@/hooks/usePoll";
import type { FishAudioS2DoctorReport, FishAudioS2Settings } from "@/types";

const selectStyle = "h-9 w-full rounded-md border bg-background px-3 text-sm";

export function FishAudioS2Page() {
  const { data: status, error: pollError, refresh } = usePoll(api.getFishAudioS2, 1500);
  const [settings, setSettings] = useState<FishAudioS2Settings | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const [doctor, setDoctor] = useState<FishAudioS2DoctorReport | null>(null);
  const [confirm, setConfirm] = useState(false);
  const logRef = useRef<HTMLPreElement>(null);
  const job = status?.job;
  const busy = job?.state === "running";

  useEffect(() => {
    if (status && !settings) setSettings(status.settings);
  }, [status, settings]);

  useEffect(() => {
    const log = logRef.current;
    log?.scrollTo({ top: log.scrollHeight });
  }, [job?.log.at(-1)]);

  function change<K extends keyof FishAudioS2Settings>(key: K, value: FishAudioS2Settings[K]) {
    setSettings(current => current && { ...current, [key]: value });
    setDoctor(null);
  }

  async function act(action: () => Promise<unknown>) {
    setPending(true);
    setError(null);
    try {
      await action();
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : String(caught));
    } finally {
      setPending(false);
      refresh();
    }
  }

  const dirty = settings && JSON.stringify(settings) !== JSON.stringify(status?.settings);
  const mayInstall = !busy && !pending && !dirty && status?.settings.fishaudios2_license_accepted;
  return (
    <div className="space-y-6">
      <div className="space-y-1">
        <h1 className="text-2xl font-semibold">Fish Audio S2 Pro</h1>
        <p className="text-sm text-muted-foreground">
          Local 44.1 kHz text-to-speech with inline delivery cues and voice cloning.
        </p>
      </div>
      {(error || pollError) && <p role="alert" className="text-sm text-destructive">{error || pollError}</p>}
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2">
            <code className="text-base">tts.fishaudios2</code>
            {status?.ready && <Badge variant="success">Ready</Badge>}
            {job?.action && <Badge variant="secondary">{job.action} · {job.state}</Badge>}
          </CardTitle>
          <CardDescription>{status?.summary ?? "Loading runtime status…"}</CardDescription>
        </CardHeader>
        {status?.supported && (
          <CardContent className="space-y-4">
            <p className="break-all font-mono text-xs text-muted-foreground">{status.dir}</p>
            {status.download_bytes > 0 && (
              <p className="text-sm text-muted-foreground">
                Model downloads need {(status.download_bytes / 2 ** 30).toFixed(2)} GiB of disk space.
              </p>
            )}
            <div className="flex flex-wrap gap-2">
              <Button disabled={!mayInstall} onClick={() => void act(async () => {
                setDoctor(null);
                await api.installFishAudioS2(status.ready);
              })}>{status.ready ? "Reinstall" : "Install"}</Button>
              <Button variant="outline" disabled={busy || pending} onClick={() => void act(async () => {
                setDoctor(await api.doctorFishAudioS2());
              })}>Doctor</Button>
              <Button variant="outline" disabled={!mayInstall} onClick={() => void act(async () => {
                setDoctor(null);
                await api.repairFishAudioS2();
              })}>Repair</Button>
              <Button variant="destructive" disabled={!status.installed || busy || pending}
                onClick={() => setConfirm(true)}>Uninstall</Button>
              {busy && (
                <Button variant="ghost" disabled={pending}
                  onClick={() => void act(api.cancelFishAudioS2)}>Cancel</Button>
              )}
            </div>
            {job?.log.length ? (
              <pre ref={logRef} className="max-h-64 overflow-auto whitespace-pre-wrap rounded-md bg-muted p-3 text-xs">
                {job.log.join("\n")}
              </pre>
            ) : null}
          </CardContent>
        )}
      </Card>
      {doctor && (
        <Card>
          <CardHeader><CardTitle>{doctor.ok ? "Runtime checks passed" : "Runtime checks found a problem"}</CardTitle></CardHeader>
          <CardContent>
            <ul className="space-y-2 text-sm">
              {doctor.checks.map(check => (
                <li key={check.name} className="flex flex-wrap items-baseline gap-2">
                  <Badge variant={check.ok ? "success" : "secondary"}>{check.ok ? "Pass" : "Check"}</Badge>
                  <strong>{check.name}</strong>
                  <span className="break-all text-muted-foreground">{check.detail}</span>
                </li>
              ))}
            </ul>
          </CardContent>
        </Card>
      )}
      {status?.supported && settings && (
        <Card>
          <CardHeader>
            <CardTitle>Runtime settings</CardTitle>
            <CardDescription>
              Building requires Git, CMake and Visual Studio 2022 C++ Build Tools.
              CUDA and Vulkan builds also need the respective SDK.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <form onSubmit={event => {
              event.preventDefault();
              void act(async () => {
                const saved = await api.saveFishAudioS2(settings);
                setSettings(saved.settings);
              });
            }} className="space-y-4">
              <fieldset disabled={busy || pending} className="grid gap-4 sm:grid-cols-2">
                <div className="space-y-2">
                  <Label htmlFor="fish-backend">Backend</Label>
                  <select id="fish-backend" className={selectStyle} value={settings.fishaudios2_backend}
                    onChange={event => change("fishaudios2_backend", event.target.value as FishAudioS2Settings["fishaudios2_backend"])}>
                    <option value="cuda">CUDA (NVIDIA)</option>
                    <option value="vulkan">Vulkan</option>
                    <option value="cpu">CPU</option>
                  </select>
                </div>
                <div className="space-y-2">
                  <Label htmlFor="fish-quantization">Model quantization</Label>
                  <select id="fish-quantization" className={selectStyle} value={settings.fishaudios2_quantization}
                    onChange={event => change("fishaudios2_quantization", event.target.value as FishAudioS2Settings["fishaudios2_quantization"])}>
                    <option value="q8_0">Q8_0</option><option value="q6_k">Q6_K</option><option value="q4_k_m">Q4_K_M</option>
                  </select>
                </div>
                {settings.fishaudios2_backend !== "cpu" && (
                  <>
                    <div className="space-y-2">
                      <Label htmlFor="fish-device">GPU index</Label>
                      <Input id="fish-device" type="number" min={0} max={255} value={settings.fishaudios2_device}
                        onChange={event => change("fishaudios2_device", Number(event.target.value))} />
                    </div>
                    <div className="space-y-2">
                      <Label htmlFor="fish-layers">GPU layers (0 for all)</Label>
                      <Input id="fish-layers" type="number" min={0} max={36} value={settings.fishaudios2_gpu_layers}
                        onChange={event => change("fishaudios2_gpu_layers", Number(event.target.value))} />
                    </div>
                    <label className="flex items-center gap-2 text-sm sm:col-span-2">
                      <input type="checkbox" checked={settings.fishaudios2_codec_cpu}
                        onChange={event => change("fishaudios2_codec_cpu", event.target.checked)} />
                      Run the audio codec on CPU
                    </label>
                  </>
                )}
                <label className="flex items-start gap-2 text-sm sm:col-span-2">
                  <input className="mt-1" type="checkbox" checked={settings.fishaudios2_license_accepted}
                    onChange={event => change("fishaudios2_license_accepted", event.target.checked)} />
                  <span>
                    I accept the <a href={status.license_url} target="_blank" rel="noreferrer" className="underline">
                      Fish Audio Research License
                    </a>. Commercial use requires a separate license.
                  </span>
                </label>
              </fieldset>
              <Button type="submit" variant="outline" disabled={!dirty || pending || busy}>Save settings</Button>
            </form>
          </CardContent>
        </Card>
      )}
      <Dialog open={confirm} onOpenChange={setConfirm}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Uninstall Fish Audio S2?</DialogTitle>
            <DialogDescription>This removes the native runtime and model downloads. Saved voice profiles are kept.</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setConfirm(false)}>Cancel</Button>
            <Button variant="destructive" disabled={pending || busy} onClick={() => {
              setConfirm(false);
              setDoctor(null);
              void act(api.uninstallFishAudioS2);
            }}>Uninstall</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
