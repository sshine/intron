;;; A compact table of recent sessions in the footer.
;;;
;;; The closest intron equivalent to `subagent-meta`: intron has one live
;;; session at a time, so there is no Subagents tab to annotate. The data is
;;; the same kind: id, title, project and when it was last active. A future
;;; subagent-aware build can reuse these primitives.

(define (field alist key default)
  (let ((pair (assoc key alist)))
    (if pair (cdr pair) default)))

(define (shorten text limit)
  (let ((line (if (string? text) text "")))
    (if (> (string-length line) limit)
        (string-append (substring line 0 (- limit 1)) "…")
        line)))

(define (take list count)
  (let loop ((list list) (count count) (out '()))
    (if (or (= count 0) (null? list))
        (reverse out)
        (loop (cdr list) (- count 1) (cons (car list) out)))))

(define-plugin
  "sessions-overview"
  "The five most recent sessions and their titles"
  (register-slot!
    "footer"
    "sessions-overview"
    (lambda ()
      (if (null? (session/list))
          ""
          (map
            (lambda (session)
              (string-append
                "· "
                (shorten (field session "id" "") 40)
                "  "
                (shorten (field session "title" "(untitled)") 50)))
            (take (session/list) 5)))))
  #f)
