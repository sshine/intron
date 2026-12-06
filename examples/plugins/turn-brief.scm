;;; A model-written brief for the completed turn, in the footer below the
;;; transcript. Port of `turn-brief` from the OpenCode plugins.
;;;
;;; Set a model in ~/.config/intron/plugins.json:
;;;
;;;   { "turn-brief": { "model": "opencode-go/claude-haiku-5-5" } }
;;;
;;; `"default"` uses the session's model; an absent model disables the plugin,
;;; so a turn never spends money unless you asked it to.

(define (field alist key default)
  (let ((pair (assoc key alist)))
    (if pair (cdr pair) default)))

(define (single-line text)
  (let loop ((index 0) (out ""))
    (if (= index (string-length text))
        out
        (let ((ch (string-ref text index)))
          (loop (+ index 1)
                (string-append out (if (or (char=? ch #\newline)
                                           (char=? ch #\return)
                                           (char=? ch #\tab))
                                       " "
                                       (string ch))))))))

(define (brief-line text limit)
  (let ((line (single-line text)))
    (if (> (string-length line) limit)
        (string-append (substring line 0 (- limit 1)) "…")
        line)))

(define-plugin
  "turn-brief"
  "A model-written brief for each completed turn"
  (let ((model (plugin/option "model"))
        (brief "")
        (pending #f))
    (define (enabled?)
      (and (string? model)
           (not (string=? model ""))
           (not (string=? model "none"))))
    (define (summary-prompt instruction transcript)
      (string-append
        instruction
        " Reply in the past tense, in plain prose, one or two sentences, "
        "with no Markdown and no trailing period.\n\n"
        "Turn transcript:\n"
        transcript))
    (register-slot!
      "footer"
      "turn-brief"
      (lambda ()
        (cond
          (pending "Brief: summarizing…")
          ((string=? brief "") "")
          (else (string-append "Brief: " brief)))))
    (register-event!
      "run-start"
      (lambda (event)
        (set! brief "")
        (set! pending #f)))
    (register-event!
      "run-end"
      (lambda (event)
        (if (enabled?)
            (begin
              (set! pending #t)
              (let* ((result (host/try-generate-text
                               (summary-prompt
                                 (string-append
                                   "You write the brief for a completed coding turn in intron. "
                                   "The turn ended as: "
                                   (field event "outcome" "succeeded")
                                   ".")
                                 (session/transcript 12000))
                               (if (string=? model "default") "" model)))
                     (reply (if (field result "ok" #f)
                                (field result "text" "")
                                "")))
                (set! brief (brief-line reply 400))
                (set! pending #f))))))
    (register-command!
      "brief"
      "Summarize the whole session with the brief model"
      (lambda (args)
        (if (not (enabled?))
            "turn-brief: set a model in plugins.json, or \"default\""
            (begin
              (set! pending #t)
              (let* ((focus (if (string=? args "") "" (string-append " Focus on: " args ".")))
                     (result (host/try-generate-text
                               (string-append
                                 "You write a short overview of an entire intron coding session. "
                                 "Reply in the past tense, in plain prose, one short paragraph, "
                                 "with no Markdown and no trailing period."
                                 focus)
                               (if (string=? model "default") "" model)))
                     (reply (if (field result "ok" #f)
                                (field result "text" "")
                                (string-append "error: "
                                               (field result "error" "unknown")))))
                (set! pending #f)
                (if (field result "ok" #f)
                    (begin
                      (set! brief (brief-line reply 500))
                      (string-append "Session brief: " brief))
                    reply))))))
    (lambda ()
      (set! pending #f))))
