import { memo, useState } from 'react'
import ReactMarkdown from 'react-markdown'
import type { Components } from 'react-markdown'
import rehypeHighlight from 'rehype-highlight'
import remarkGfm from 'remark-gfm'
import type { TimelineMessage } from '../mock'

interface TimelineRowProps {
  message: TimelineMessage
  isStreaming?: boolean
}

const REMARK_PLUGINS = [remarkGfm]
const REHYPE_PLUGINS = [rehypeHighlight]

const MARKDOWN_COMPONENTS: Components = {
  a: ({ href, children }) => (
    <a
      href={href}
      rel="noreferrer noopener"
      onClick={(e) => {
        e.preventDefault()
      }}
    >
      {children}
    </a>
  )
}

export const TimelineRow = memo(function TimelineRow({
  message,
  isStreaming = false
}: TimelineRowProps) {
  const [collapsed, setCollapsed] = useState(
    message.toolCall?.defaultCollapsed ?? true
  )

  return (
    <article className={`msg msg--${message.role}`}>
      <header className="msg-header">
        <span className="msg-role">{message.role}</span>
        <span className="msg-id">{message.id}</span>
        {isStreaming && <span className="msg-id">[streaming]</span>}
      </header>

      <div className="msg-body">
        <ReactMarkdown
          remarkPlugins={REMARK_PLUGINS}
          rehypePlugins={REHYPE_PLUGINS}
          components={MARKDOWN_COMPONENTS}
        >
          {message.markdown}
        </ReactMarkdown>
      </div>

      {message.toolCall && (
        <div className="tool-card">
          <button
            type="button"
            className="tool-card-toggle"
            aria-expanded={!collapsed}
            onClick={() => setCollapsed((prev) => !prev)}
          >
            <span>Tool: {message.toolCall.title}</span>
            <span>{collapsed ? 'Show' : 'Hide'}</span>
          </button>
          {!collapsed && (
            <pre className="tool-card-output">{message.toolCall.output}</pre>
          )}
        </div>
      )}
    </article>
  )
})
