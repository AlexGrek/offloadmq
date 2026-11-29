import { memo } from 'react'
import { motion } from 'framer-motion'
import { Download, Loader2, Plus, Zap } from 'lucide-react'
import { cn } from '@/lib/utils'
import { Skeleton } from '@/components/ui/skeleton'
import { LoadingImage } from '@/components/LoadingImage'
import { imageThumbnailUrl, type ImageJobDetails } from '../../api/images'
import type { RunningJobItem } from '../../api/progress'
import {
  jobPromptTitle,
  jobTechMeta,
  imageJobIsExecuting,
  imageJobIsHighPriority,
  imageJobIsQueued,
  imageJobStatusLabel,
  lastOutputImageId,
} from '../../lib/imggen'
import { useDownloadedImages } from '@/lib/downloadedImages'
import { WorkflowBadge } from './WorkflowBadge'
import { ImageQueueEstimate } from './ImageQueueEstimate'
import { useMorph } from '@/lib/motion'

const TERMINAL = new Set(['completed', 'failed', 'canceled'])
export const IMGGEN_NEW_PANEL = 'new' as const

type ImageJobHistorySidebarProps = {
  jobs: ImageJobDetails[]
  /** `'new'` or a job id */
  activePanel: string
  token: string | null
  /** Bust thumbnail cache after image delete / storage changes. */
  mediaRevision?: number
  loading?: boolean
  /** Live status from progress drawer poll cache (`last_poll_status`). */
  statusOverrides?: Record<string, string>
  /** In-flight image work from the Progress feed (all image sources); drives the estimated queue time. */
  runningJobs?: RunningJobItem[]
  /** Whether the current user can promote regular queued jobs to high priority. */
  isAdmin?: boolean
  /** Job id whose priority update request is currently in flight. */
  priorityBusyJobId?: string | null
  onSelectNew: () => void
  onSelectJob: (jobId: string) => void
  onTogglePriority?: (jobId: string, nextHighPriority: boolean) => void
}

function statusLabel(status: string): string | null {
  if (TERMINAL.has(status)) return null
  return imageJobStatusLabel(status)
}

export const ImageJobHistorySidebar = memo(function ImageJobHistorySidebar({
  jobs,
  activePanel,
  token,
  mediaRevision = 0,
  loading,
  statusOverrides,
  runningJobs,
  isAdmin,
  priorityBusyJobId,
  onSelectNew,
  onSelectJob,
  onTogglePriority,
}: ImageJobHistorySidebarProps) {
  const isNewActive = activePanel === IMGGEN_NEW_PANEL
  const downloadedImages = useDownloadedImages()

  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden">
      <button
        type="button"
        onClick={onSelectNew}
        data-testid="imggen-pipeline-new"
        className={cn(
          'mx-1 mt-1 flex shrink-0 items-center gap-2 rounded-lg px-3 py-2.5 text-left text-sm font-medium transition-colors',
          isNewActive
            ? 'bg-sidebar-accent text-sidebar-accent-foreground'
            : 'text-sidebar-foreground hover:bg-sidebar-accent/50',
        )}
      >
        <Plus className="size-4 shrink-0" />
        New
      </button>

      <ImageQueueEstimate running={runningJobs ?? EMPTY_RUNNING} history={jobs} />

      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain py-1 px-1">
        {loading ? (
          <ul
            className="space-y-1"
            role="status"
            aria-label="Loading jobs"
            data-testid="imggen-pipelines-skeleton"
          >
            {[0, 1, 2, 3, 4].map(i => (
              <li key={i} className="flex min-h-17 flex-col justify-center gap-1.5 rounded-lg bg-sidebar-accent/40 px-3 py-2">
                <Skeleton className="h-3 w-4/5 bg-sidebar-accent" />
                <Skeleton className="h-2.5 w-3/5 bg-sidebar-accent" />
                <Skeleton className="h-2.5 w-1/4 bg-sidebar-accent" />
              </li>
            ))}
          </ul>
        ) : jobs.length === 0 ? (
          <p className="px-3 py-4 text-center text-xs text-muted-foreground">No jobs yet</p>
        ) : (
          <ul className="space-y-1">
            {jobs.map((job, i) => (
              <PipelineRow
                key={job.job_id}
                job={job}
                index={i}
                active={activePanel === job.job_id}
                status={statusOverrides?.[job.job_id] ?? job.status}
                downloaded={job.files.some(
                  f => f.direction === 'output' && downloadedImages.has(f.image_id),
                )}
                token={token}
                mediaRevision={mediaRevision}
                isAdmin={isAdmin}
                priorityBusy={priorityBusyJobId === job.job_id}
                onSelect={onSelectJob}
                onTogglePriority={onTogglePriority}
              />
            ))}
          </ul>
        )}
      </div>
    </div>
  )
})

const EMPTY_RUNNING: RunningJobItem[] = []

type PipelineRowProps = {
  job: ImageJobDetails
  /** Position in the list — staggers the one-time enter animation. */
  index: number
  active: boolean
  /** Effective status (progress-feed override, else the job's own). */
  status: string
  downloaded: boolean
  token: string | null
  mediaRevision: number
  isAdmin?: boolean
  priorityBusy?: boolean
  onSelect: (jobId: string) => void
  onTogglePriority?: (jobId: string, nextHighPriority: boolean) => void
}

/**
 * One pipeline entry. Memoized so a poll that changes one job re-renders one row.
 * No `layout` prop: framer-motion would measure every row on every render.
 */
const PipelineRow = memo(function PipelineRow({
  job,
  index,
  active,
  status,
  downloaded,
  token,
  mediaRevision,
  isAdmin,
  priorityBusy,
  onSelect,
  onTogglePriority,
}: PipelineRowProps) {
  const morph = useMorph()
  const outputId = lastOutputImageId(job)
  const bgUrl = outputId ? imageThumbnailUrl(outputId, token, mediaRevision) : null
  const inProgress = statusLabel(status)
  const executing = imageJobIsExecuting(status)
  const highPriority = imageJobIsHighPriority(job)
  const canTogglePriority =
    Boolean(onTogglePriority) &&
    imageJobIsQueued(status, job.started_at) &&
    Boolean(isAdmin || highPriority)

  return (
    <motion.li
      className="relative"
      initial={{ opacity: 0, x: -6 }}
      animate={{ opacity: 1, x: 0 }}
      transition={morph.reduced ? { duration: 0 } : { delay: Math.min(index, 15) * 0.03, duration: 0.2 }}
    >
      <button
        type="button"
        onClick={() => onSelect(job.job_id)}
        data-testid={`imggen-pipeline-item-${job.job_id}`}
        className={cn(
          'group/pipeline relative w-full overflow-hidden rounded-lg text-left transition-colors',
          'min-h-17 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring',
          active ? 'shadow-sm' : 'ring-1 ring-sidebar-border hover:ring-sidebar-accent',
        )}
      >
        {active && (
          <motion.span
            layoutId="imggen-active-pipeline"
            transition={morph.spring}
            aria-hidden
            className="pointer-events-none absolute inset-0 z-20 rounded-lg border-2 border-sidebar-primary"
          />
        )}
        {/* Plain tile fill; also the placeholder a thumbnail fades in over. */}
        <div
          className={cn(
            'absolute inset-0',
            active ? 'bg-sidebar-accent' : 'bg-sidebar-accent/40',
          )}
          aria-hidden
        />
        {bgUrl && (
          <>
            <LoadingImage
              key={`${job.job_id}-${outputId}-${mediaRevision}`}
              src={bgUrl}
              alt=""
              aria-hidden
              loading="lazy"
              decoding="async"
              placeholderClassName="opacity-0"
              className="absolute inset-0 h-full w-full scale-105 object-cover blur-[3px] saturate-[0.9] dark:saturate-[0.75] dark:brightness-[0.6] brightness-[0.95]"
            />
            <div
              className="absolute inset-0 bg-linear-to-br from-background/72 via-background/55 to-background/76 dark:from-background/78 dark:via-background/62 dark:to-background/82"
              aria-hidden
            />
          </>
        )}

        <div className="relative z-10 flex min-h-17 flex-col justify-center gap-0.5 px-3 py-2">
          <div className="flex items-start justify-between gap-1.5">
            <p className="line-clamp-2 min-w-0 flex-1 text-xs font-semibold leading-snug text-foreground">
              {jobPromptTitle(job.prompt, 72)}
            </p>
            <div className="flex shrink-0 items-center gap-1">
              {downloaded && (
                <span
                  title="Downloaded"
                  data-testid={`imggen-pipeline-downloaded-${job.job_id}`}
                >
                  <Download className="size-3 text-muted-foreground" aria-label="Downloaded" />
                </span>
              )}
              <WorkflowBadge workflow={job.workflow} />
            </div>
          </div>
          <span className="truncate font-mono text-[10px] text-muted-foreground/80">
            {jobTechMeta(job)}
          </span>
          <div className={cn('flex items-center gap-1.5', canTogglePriority && 'pr-7')}>
            {inProgress ? (
              <span className="inline-flex w-fit items-center gap-1 text-[10px] text-muted-foreground">
                <span
                  className={cn(
                    'size-1.5 rounded-full',
                    executing
                      ? 'animate-pulse bg-primary/80'
                      : 'bg-muted-foreground/50',
                  )}
                />
                {inProgress}
              </span>
            ) : status === 'failed' ? (
              <span className="text-[10px] font-medium text-destructive">Failed</span>
            ) : status === 'completed' ? (
              <span className="text-[10px] text-muted-foreground">Completed</span>
            ) : (
              <span className="text-[10px] text-muted-foreground">
                {imageJobStatusLabel(status)}
              </span>
            )}
            {highPriority && (
              <span
                className="inline-flex items-center gap-0.5 text-[10px] font-medium text-amber-600 dark:text-amber-400"
                data-testid={`imggen-pipeline-high-priority-${job.job_id}`}
              >
                <Zap className="size-2.5 fill-current" aria-hidden />
                High
              </span>
            )}
          </div>
        </div>
      </button>
      {canTogglePriority && (
        <button
          type="button"
          disabled={priorityBusy}
          onClick={() => onTogglePriority?.(job.job_id, !highPriority)}
          title={highPriority ? 'Remove high priority' : 'Set high priority'}
          aria-label={highPriority ? 'Remove high priority' : 'Set high priority'}
          aria-pressed={highPriority}
          data-testid={`imggen-pipeline-priority-toggle-${job.job_id}`}
          className={cn(
            'absolute bottom-1.5 right-2 z-20 inline-flex size-6 items-center justify-center rounded-md border transition-colors',
            'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50',
            highPriority
              ? 'border-amber-500/40 bg-amber-500/15 text-amber-600 hover:bg-amber-500/25 dark:text-amber-400'
              : 'border-sidebar-border bg-background/80 text-muted-foreground hover:bg-sidebar-accent hover:text-amber-500',
          )}
        >
          {priorityBusy ? (
            <Loader2 className="size-3 animate-spin" />
          ) : (
            <Zap className={cn('size-3', highPriority && 'fill-current')} />
          )}
        </button>
      )}
    </motion.li>
  )
})
