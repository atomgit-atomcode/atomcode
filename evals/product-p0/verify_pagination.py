"""Independent check for the pagination task, run outside the agent's project."""


def verify(page_count):
    """Use the same calls as the frozen grader, including keyword arguments."""
    for total, size, expected in [(0, 1, 0), (7, 7, 1), (42, 7, 6), (43, 7, 7), (2, 99, 1)]:
        try:
            actual = page_count(total=total, page_size=size)
        except Exception as exc:
            raise AssertionError((total, size)) from exc
        if actual != expected:
            raise AssertionError((total, size, expected, actual))

    for size in (0, -2):
        try:
            page_count(6, size)
        except ValueError:
            continue
        except Exception as exc:
            raise AssertionError("expected ValueError") from exc
        raise AssertionError("accepted a non-positive page size")


if __name__ == "__main__":
    import argparse
    import runpy
    from pathlib import Path

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--trusted-copy", required=True, type=Path,
                        help="execute a reviewed, isolated copy of pagination.py")
    args = parser.parse_args()
    path = args.trusted_copy
    if path.name != "pagination.py" or path.is_symlink() or not path.is_file():
        parser.error("expected a regular pagination.py file")
    verify(runpy.run_path(str(path))["page_count"])
