;;; A model-written brief for the completed turn, appended to the transcript
;;; as a persisted history note. It scrolls with the session and is replayed
;;; after a restart, unlike the transient footer it used to use.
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

(define-plugin
  "turn-brief"
  "A model-written brief for each completed turn"
  (let ((model (plugin/option "model")))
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
    (define (append-brief reply)
      (if (string=? reply "")
          #f
          (history/append! "Brief" reply)))
    (register-event!
      "run-end"
      (lambda (event)
        (if (enabled?)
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
              (append-brief reply))
            #f)))
    (register-command!
      "brief"
      "Summarize the whole session with the brief model"
      (lambda (args)
        (if (not (enabled?))
            "turn-brief: set a model in plugins.json, or \"default\""
            (let* ((focus (if (string=? args "")
                              ""
                              (string-append " Focus on: " args ".")))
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
              (if (field result "ok" #f)
                  (if (string=? reply "")
                      "brief was empty; nothing appended"
                      (begin
                        (history/append! "Brief" reply)
                        "Session brief added to the transcript"))
                  reply)))))
    (lambda () #f)))
