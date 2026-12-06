;;; What the running turn is doing right now, above the composer.
;;;
;;; Port of `session-activity` from the OpenCode plugins. It reads the event
;;; stream rather than the transcript, so it costs nothing per frame: a tool
;;; call sets a verb, a streamed text delta says Composing, and the end of the
;;; run clears the line.

(define (field alist key default)
  (let ((pair (assoc key alist)))
    (if pair (cdr pair) default)))

(define (tool-verb name)
  (cond
    ((string=? name "bash") "Calling the shell…")
    ((string=? name "read") "Skimming…")
    ((string=? name "edit") "Editing…")
    ((string=? name "write") "Editing…")
    ((string=? name "apply_patch") "Patching…")
    ((string=? name "grep") "Grepping…")
    ((string=? name "glob") "Globbing…")
    ((string=? name "skill_load") "Reading a skill…")
    ((string=? name "eval") "Evaluating…")
    (else "Tinkering…")))

(define-plugin
  "session-activity"
  "The running turn's current action, shown above the composer"
  (let ((word ""))
    (register-event!
      "run-start"
      (lambda (event)
        (set! word "Thinking…")))
    (register-event!
      "tool-start"
      (lambda (event)
        (set! word (tool-verb (field event "name" "")))))
    (register-event!
      "tool-end"
      (lambda (event)
        (set! word "Thinking…")))
    (register-event!
      "message-update"
      (lambda (event)
        (let* ((update (field event "update" '()))
               (kind (field update "type" "")))
          (cond
            ((string=? kind "delta") (set! word "Composing…"))
            ((string=? kind "thinkingDelta") (set! word "Thinking…"))
            (else #f)))))
    (register-event!
      "run-end"
      (lambda (event)
        (set! word "")))
    (register-event!
      "agent-end"
      (lambda (event)
        (set! word "")))
    (register-slot!
      "composer"
      "session-activity"
      (lambda () word))
    (lambda ()
      (set! word ""))))
